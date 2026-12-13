use super::*;
use moq_net_v22::{SessionError, Timescale, datagram, origin, session, track};
use moq_tokio_v22::server;
use std::sync::Weak;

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
    let link = room.link.as_ref().ok_or(OFFLINE)?;
    if !link.media.has(media::Kind::Video) && !link.media.has(media::Kind::Audio) {
        return Err(ApiError(StatusCode::NOT_IMPLEMENTED, "media_not_supported"));
    }
    Ok(Json(json!({
        "ticket": service.viewers.insert(link, false)?,
        "port": service.device_port,
        "path": ENDPOINT,
        "namespace": NAMESPACE,
        "instanceId": link.instance,
        "expiresInMs": TICKET_AGE.as_millis(),
        "mediaDatagramSupported": link.media.supports_packets(),
    })))
}

pub(super) async fn serve(request: server::Request, link: Arc<Link>) -> Result<()> {
    let mut closing = link.close.subscribe();
    let origin = moq::limited_origin(CACHE_BYTES);
    let route = origin.route(NAMESPACE, origin::RouteOptions::default())?;
    let broadcast = route.broadcast();
    let create = |kind: media::Kind| {
        link.media
            .has(kind)
            .then(|| {
                broadcast
                    .create_track(
                        kind.name(),
                        track::Info::default()
                            .with_timescale(Timescale::MICRO)
                            .with_max_age(kind.max_age()),
                    )
                    .context("create viewer track")
            })
            .transpose()
    };
    let video = create(media::Kind::Video)?;
    let audio = create(media::Kind::Audio)?;
    let packets = |kind: media::Kind| -> Result<Option<datagram::Producer>> {
        let Some(relay) = link.media.packets(kind) else {
            return Ok(None);
        };
        let mut track = broadcast
            .create_datagrams(kind.datagram_name(), datagram::Info::default())
            .context("create viewer Datagrams")?;
        track.set_scheduled_source(relay.clone(), relay.options())?;
        Ok(Some(track))
    };
    let video_packets = packets(media::Kind::Video)?;
    let audio_packets = packets(media::Kind::Audio)?;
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
    tokio::select! {
        biased;
        _ = closing.wait_for(|closed| *closed) => session.abort(SessionError::Cancel.into()),
        _ = session.closed() => (),
        // On one-track error drop that publication; the other track keeps running.
        _ = async { tokio::join!(
            media::publish(media::Kind::Video, &link, video),
            media::publish(media::Kind::Audio, &link, audio),
            datagrams::publish(&link,media::Kind::Video,video_packets),
            datagrams::publish(&link,media::Kind::Audio,audio_packets),
        ); } => session.abort(SessionError::Cancel.into()),
    }
    Ok(())
}
