use super::*;
use moq_net_v22::{
    SessionError, Timescale, Timestamp, broadcast, datagram, frame, origin, session, track,
};
use moq_tokio_v22::server;
use std::sync::Weak;
use std::sync::atomic::{AtomicU64,Ordering};
use std::task::Poll;

pub(super) const ENDPOINT: &str = "/api/v1/remote-control/media/moq";
pub(super) const PER_ROOM: usize = 4;
const NAMESPACE: &str = "room-media";
const MAX_TICKETS: usize = MAX_ROOMS * PER_ROOM;
const TICKET_AGE: Duration = Duration::from_secs(10);
const SETUP_TIMEOUT: Duration = Duration::from_secs(4);
const CACHE_BYTES: u64 = 768 * 1024;

#[derive(Default)]
pub(super) struct Tickets(Mutex<BTreeMap<TokenHash, Ticket>>);

struct Ticket {
    expires: Instant,
    link: Weak<Link>,
    control: bool,
}

impl Tickets {
    pub(super) fn insert(&self, link: &Arc<Link>, control: bool) -> Result<String, ApiError> {
        let mut tickets = self.0.lock().unwrap();
        let now = Instant::now();
        tickets.retain(|_, t| {
            t.expires > now && t.link.upgrade().is_some_and(|link| !*link.close.borrow())
        });
        let room = Arc::downgrade(link);
        if tickets.len() >= MAX_TICKETS * 2
            || tickets
                .values()
                .filter(|t| t.control == control && t.link.ptr_eq(&room))
                .count()
                >= PER_ROOM
        {
            return Err(ApiError(
                StatusCode::TOO_MANY_REQUESTS,
                "media_ticket_limit",
            ));
        }
        let (token, hash) = issue_token()?;
        tickets.insert(
            hash,
            Ticket {
                expires: now + TICKET_AGE,
                link: room,
                control,
            },
        );
        Ok(token)
    }

    pub(super) fn redeem(&self, value: &[u8], control: bool) -> Option<Arc<Link>> {
        if value.len() != 64 {
            return None;
        }
        let mut tickets = self.0.lock().unwrap();
        let key = token_hash(value);
        if tickets.get(&key)?.control != control {
            return None;
        }
        let ticket = tickets.remove(&key)?;
        if ticket.expires <= Instant::now() {
            return None;
        }
        ticket.link.upgrade().filter(|link| !*link.close.borrow())
    }
}

pub(super) async fn issue(
    State(service): State<Arc<RemoteControlService>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let registry = service.registry.lock().unwrap();
    let room = authorized_room(&registry.rooms, &id, &headers)?;
    if room.evaluation { return Err(ApiError(StatusCode::CONFLICT,"evaluation_ticket_required")); }
    let link = room.link.as_ref().ok_or(OFFLINE)?;
    Ok(Json(json!({
        "ticket": service.viewers.insert(link, false)?,
        "port": service.device_port,
        "path": ENDPOINT,
        "namespace": NAMESPACE,
        "catalogTrack": media_catalog::NAME,
        "instanceId": link.instance,
        "expiresInMs": TICKET_AGE.as_millis(),
    })))
}

struct Publication(JoinHandle<()>);

impl Drop for Publication {
    fn drop(&mut self) {
        self.0.abort();
    }
}

struct Catalog<'a> {
    repair: bool,
    count: Option<Arc<AtomicU64>>,
    broadcast: broadcast::Producer,
    track: track::Producer,
    active: BTreeMap<String, Publication>,
    link: &'a Arc<Link>,
}

impl Catalog<'_> {
    fn publish(&mut self, snapshot: &media_catalog::Snapshot) -> Result<()> {
        let mut active = BTreeMap::new();
        for entry in snapshot.entries.values() {
            let live = entry.live.clone();
            let name = live.name.clone();
            let publication = if let Some(existing) = self.active.remove(&name) {
                existing
            } else if let Some(relay) = &live.packets {
                let mut track = self
                    .broadcast
                    .create_datagrams(name.as_str(), datagram::Info::default())
                    .context("create viewer datagrams")?;
                let mut options=relay.options();
                if !self.repair { options.repair=None; }
                if let Some(count)=&self.count {
                    track.set_scheduled_source(Arc::new(CountRepairs(relay.clone(),count.clone())),options)?;
                } else {track.set_scheduled_source(relay.clone(), options)?;}
                Publication(tokio::spawn(datagrams::publish(live, track)))
            } else {
                let kind = live.spec.kind;
                let track = self
                    .broadcast
                    .create_track(
                        name.as_str(),
                        track::Info::default()
                            .with_timescale(Timescale::MICRO)
                            .with_max_age(kind.max_age()),
                    )
                    .context("create viewer media track")?;
                let link = self.link.clone();
                Publication(tokio::spawn(async move {
                    media::publish(live, &link, track).await
                }))
            };
            active.insert(name, publication);
        }
        self.track.write_frame(frame::Frame::new(
            Timestamp::unscaled(snapshot.revision),
            snapshot.encode()?,
        ))?;
        self.active = active;
        Ok(())
    }
}

struct CountRepairs(Arc<datagrams::Relay>,Arc<AtomicU64>);
struct CountingReader(Box<dyn datagram::Source>,Arc<AtomicU64>);
impl datagram::SourceFactory for CountRepairs{
    fn subscribe(&self)->Box<dyn datagram::Source>{Box::new(CountingReader(self.0.subscribe(),self.1.clone()))}
}
impl datagram::Source for CountingReader{
    fn clone_source(&self)->Box<dyn datagram::Source>{Box::new(Self(self.0.clone_source(),self.1.clone()))}
    fn poll_datagram(&mut self,w:&kio::Waiter,max:usize,hint:Option<u64>)->Poll<moq_net_v22::Result<Option<datagram::Datagram>>>{
        let p=self.0.poll_datagram(w,max,hint);
        if hint.is_some() && matches!(p,Poll::Ready(Ok(Some(_)))){self.1.fetch_add(1,Ordering::Relaxed);}
        p
    }
}
pub(super) async fn serve(request: server::Request, link: Arc<Link>) -> Result<()> {
    serve_with_repair(request,link,true,None,None).await
}

pub(super) async fn serve_with_repair(request: server::Request, link: Arc<Link>, repair:bool, count:Option<Arc<AtomicU64>>,
    mut ending:Option<watch::Receiver<bool>>) -> Result<()> {
    let mut closing = link.close.subscribe();
    let origin = moq::limited_origin(CACHE_BYTES);
    let route = origin.route(NAMESPACE, origin::RouteOptions::default())?;
    let broadcast = route.broadcast();
    let track = broadcast
        .create_track(
            media_catalog::NAME,
            track::Info::default().with_priority(100),
        )
        .context("create viewer catalog")?;
    let mut catalog = Catalog {
        repair,
        count,
        broadcast: broadcast.clone(),
        track,
        active: BTreeMap::new(),
        link: &link,
    };
    let mut updates = link.media.catalog.updates.subscribe();
    let first = updates.borrow_and_update().clone();
    catalog.publish(&first)?;
    let mut limits = session::Limits::default();
    // This transport is publisher-only; a viewer never gets an upstream route.
    limits.announces = 0;
    let session = tokio::select! {
        biased;
        _ = closing.wait_for(|closed| *closed) => return Ok(()),
        session = tokio::time::timeout(SETUP_TIMEOUT, async {
            request.with_publisher(&origin).with_limits(limits).ok().await
        }) => session??,
    };
    let result = tokio::select! {
        biased;
        _ = async {let _=ending.as_mut().unwrap().wait_for(|v|*v).await;},if ending.is_some()=>Ok(()),
        _ = closing.wait_for(|closed| *closed) => Ok(()),
        _ = session.closed() => return Ok(()),
        result = async {
            while updates.changed().await.is_ok() {
                let snapshot = updates.borrow_and_update().clone();
                catalog.publish(&snapshot)?;
            }
            Ok(())
        } => result,
    };
    session.abort(SessionError::Cancel.into());
    result
}
