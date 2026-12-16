use super::*;
use axum::body::Body;
use axum::http::Method;
use bytes::{BufMut, Bytes, BytesMut};
use futures_util::stream;
use media_catalog::{Format, LiveTrack, Registry, Spec, Transport};
use moq_net_v22::{StreamError, Timescale, broadcast, frame, group, track};
use std::convert::Infallible;

const FIRST_PACKET: Duration = Duration::from_secs(4);
const SLOW_READER: Duration = Duration::from_millis(750);
const VIEWERS_PER_TRACK: usize = 4;

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "lowercase")]
pub(super) enum Kind {
    Video,
    Audio,
}

impl Kind {
    pub(super) fn rank(self) -> u8 {
        match self {
            Self::Video => 32,
            Self::Audio => 90,
        }
    }
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Video => "video",
            Self::Audio => "audio",
        }
    }

    fn max_packet(self) -> u64 {
        match self {
            Self::Video => 256 * 1024,
            Self::Audio => 16 * 1024,
        }
    }

    pub(super) fn max_age(self) -> Duration {
        match self {
            Self::Video => Duration::from_millis(500),
            Self::Audio => Duration::from_millis(250),
        }
    }
}

pub(super) struct Media {
    pub(super) catalog: Registry,
    pub(super) key: Arc<tokio::sync::Notify>,
    device: broadcast::Consumer,
    progress: watch::Sender<Option<u64>>,
    instance: String,
    closing: watch::Receiver<bool>,
}

impl Media {
    pub fn new(
        device: broadcast::Consumer,
        progress: watch::Sender<Option<u64>>,
        instance: &str,
        closing: watch::Receiver<bool>,
        key: Arc<tokio::sync::Notify>,
    ) -> Self {
        Self {
            catalog: Registry::new(),
            key,
            device,
            progress,
            instance: instance.into(),
            closing,
        }
    }

    pub fn update(&self, specs: BTreeMap<String, (Spec, Format)>) {
        self.catalog.replace(specs, |spec, name| {
            let (close, closing) = watch::channel(false);
            let packets = (spec.binding.transport == Transport::Datagram).then(|| {
                datagrams::Relay::new(
                    self.device.clone(),
                    spec.kind,
                    spec.binding.name.clone(),
                    self.instance.clone(),
                    self.closing.clone(),
                    closing,
                    spec.binding.primary.then(|| self.key.clone()),
                )
            });
            LiveTrack {
                spec,
                name,
                close,
                packets,
                slots: Arc::new(Semaphore::new(VIEWERS_PER_TRACK)),
            }
        });
    }

    pub fn has(&self, kind: Kind) -> bool {
        self.primary(kind, Transport::Stream).is_some()
    }

    pub(super) fn primary(&self, kind: Kind, transport: Transport) -> Option<Arc<LiveTrack>> {
        self.catalog
            .updates
            .borrow()
            .entries
            .values()
            .find(|entry| {
                let spec = &entry.live.spec;
                spec.kind == kind && spec.binding.primary && spec.binding.transport == transport
            })
            .map(|entry| entry.live.clone())
    }
    pub(super) fn supports_packets(&self) -> bool {
        self.primary(Kind::Video, Transport::Datagram).is_some()
    }

    pub(super) fn rate_window(&self) -> (bool, (u64,u64,u64)) {
        let snapshot=self.catalog.updates.borrow();
        let mut viewers=0;
        let mut primary=0;
        let mut counts=(0,0,0);
        for entry in snapshot.entries.values().filter(|e|e.live.spec.kind==Kind::Video) {
            let n=VIEWERS_PER_TRACK-entry.live.slots.available_permits();
            viewers+=n;
            if entry.live.spec.binding.primary && let Some(relay)=&entry.live.packets {
                primary=n;
                counts=relay.take_pressure();
            }
        }
        (viewers==1 && primary==1, counts)
    }

    // This acknowledges consumption by the Hub, the subscriber on the phone
    // hop. A second HTTP reader can join behind the first one's progress.
    fn consumed(&self, pts: u64) {
        self.progress.send_if_modified(|last| {
            if last.is_some_and(|v| v >= pts) {
                return false;
            }
            *last = Some(pts);
            true
        });
    }
}

pub(super) async fn video(
    State(service): State<Arc<RemoteControlService>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    method: Method,
) -> Result<Response, ApiError> {
    open(&service, &id, &headers, method, Kind::Video).await
}

pub(super) async fn audio(
    State(service): State<Arc<RemoteControlService>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    method: Method,
) -> Result<Response, ApiError> {
    open(&service, &id, &headers, method, Kind::Audio).await
}

async fn open(
    service: &RemoteControlService,
    id: &str,
    headers: &HeaderMap,
    method: Method,
    kind: Kind,
) -> Result<Response, ApiError> {
    let (link, mut closing) = {
        let registry = service.registry.lock().unwrap();
        let room = authorized_room(&registry.rooms, id, headers)?;
        if room.evaluation { return Err(ApiError(StatusCode::CONFLICT,"evaluation_ticket_required")); }
        let link = room.link.as_ref().ok_or(OFFLINE)?;
        (link.clone(), link.close.subscribe())
    };
    let track = link
        .media
        .primary(kind, Transport::Stream)
        .ok_or(ApiError(StatusCode::NOT_IMPLEMENTED, "media_not_supported"))?;
    let headers = [
        (header::CONTENT_TYPE, "application/octet-stream"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (
            axum::http::HeaderName::from_static("x-accel-buffering"),
            "no",
        ),
    ];
    if method == Method::HEAD {
        return Ok((headers, ()).into_response());
    }
    let permit = track
        .slots
        .clone()
        .try_acquire_owned()
        .map_err(|_| ApiError(StatusCode::TOO_MANY_REQUESTS, "media_viewer_limit"))?;
    let (tx, mut rx) = mpsc::channel::<Bytes>(2);
    let mut retired = closing.clone();
    tokio::spawn(async move {
        let _permit = permit;
        let mut last = None;
        let mut removed = track.close.subscribe();
        tokio::select! {
            biased;
            _ = retired.wait_for(|v| *v) => (),
            _ = removed.wait_for(|v| *v) => (),
            _ = tx.closed() => (),
            result = relay(&track.spec, &link, Destination::Http(&tx), &mut last) => {
                if let Err(error) = result {
                    tracing::debug!(track = kind.name(), %error, "room media subscription ended");
                }
            }
        }
    });
    // A missing permission or an advertised but absent track must not produce
    // a misleading 200. Dropping rx cancels both a pending subscribe and a read.
    let first = tokio::select! {
        biased;
        _ = closing.wait_for(|v| *v) => return Err(ApiError(StatusCode::CONFLICT, "device_connection_changed")),
        packet = tokio::time::timeout(FIRST_PACKET, rx.recv()) => packet
            .map_err(|_| ApiError(StatusCode::GATEWAY_TIMEOUT, "media_start_timeout"))?
            .ok_or(ApiError(StatusCode::SERVICE_UNAVAILABLE, "media_unavailable"))?,
    };
    let body = stream::unfold(
        (Some(first), rx, closing),
        |(first, mut rx, mut closing)| async move {
            let packet = tokio::select! {
                biased;
                _ = closing.wait_for(|v| *v) => return None,
                packet = async { match first { Some(packet) => Some(packet), None => rx.recv().await } } => packet?,
            };
            Some((Ok::<_, Infallible>(packet), (None, rx, closing)))
        },
    );
    Ok((headers, Body::from_stream(body)).into_response())
}

enum Destination<'a> {
    Http(&'a mpsc::Sender<Bytes>),
    Moq(&'a track::Producer),
}

pub(super) async fn publish(live: Arc<LiveTrack>, link: &Link, downstream: track::Producer) {
    let mut demand = downstream.demand();
    let mut last = None;
    while let Ok(wanted) = demand.wanted_changed().await {
        if !wanted {
            continue;
        }
        let Ok(_permit) = live.slots.clone().try_acquire_owned() else {
            return;
        };
        tokio::select! {
            result = demand.wanted_changed() => {
                if !matches!(result, Ok(false)) { return; }
            }
            result = relay(&live.spec, link, Destination::Moq(&downstream), &mut last) => {
                if let Err(error) = result {
                    tracing::debug!(track = %live.name, %error, "room viewer track ended");
                }
                return;
            }
        }
    }
}

async fn relay(
    spec: &Spec,
    link: &Link,
    destination: Destination<'_>,
    last: &mut Option<u64>,
) -> Result<()> {
    let kind = spec.kind;
    let track = link.media.device.track(spec.binding.name.as_str())?;
    let range = match kind {
        Kind::Video => track::Range::default(),
        Kind::Audio => track::Range::from(track::Start::Live {
            min: Some(Duration::ZERO),
            max: Some(Duration::from_millis(60)),
        })
        .with_order(track::Order::Ascending),
    };
    let mut reader = track
        .subscribe(track::Subscription::default().with_ranges([range]))
        .await?
        .ordered();
    ensure!(
        reader.info().timescale == Some(Timescale::MICRO),
        "invalid media timescale"
    );
    let mut next = reader.next_item().await?;
    while let Some(item) = next {
        let lost = match item {
            track::Item::Group(mut group) => {
                match forward_group(spec, link, &mut group, last, &destination).await {
                    Ok(()) => false,
                    Err(error) => match error.downcast_ref::<moq_net_v22::Error>() {
                        Some(moq_net_v22::Error::Stream(StreamError::Old)) => false,
                        Some(moq_net_v22::Error::Stream(_) | moq_net_v22::Error::Lagged) => true,
                        _ => return Err(error),
                    },
                }
            }
            track::Item::Gap { error, .. } => {
                !matches!(error, moq_net_v22::Error::Stream(StreamError::Old))
            }
            _ => anyhow::bail!("unknown media track item"),
        };
        // refresh() asks immediately; hold its ticket until the next group
        // without blocking delivery. Expired GOPs already have a newer group.
        let refresh = (lost && kind == Kind::Video).then(|| reader.refresh());
        next = reader.next_item().await?;
        drop(refresh);
    }
    Ok(())
}

async fn forward_group(
    spec: &Spec,
    link: &Link,
    group: &mut group::Consumer,
    last: &mut Option<u64>,
    destination: &Destination<'_>,
) -> Result<()> {
    let kind = spec.kind;
    // Each video group starts with an independently decodable frame. Never
    // feed a delta from a partially delivered GOP into the next decode chain.
    let mut expected = 0;
    let mut downstream: Option<group::Producer> = None;
    while let Some(mut frame) = group.next_frame().await? {
        let index = group.index() - 1;
        ensure!(frame.size <= kind.max_packet(), "media packet too large");
        let pts = frame.timestamp.value();
        let packet = frame.read_all().await?;
        let meta = header_of(&packet)?;
        ensure!(
            meta.version == 1
                && meta.instance_id == link.instance
                && meta.timestamp_us.parse::<u64>()? == pts,
            "media frame identity or timestamp mismatch"
        );
        let contiguous = match kind {
            Kind::Video => {
                ensure!(
                    meta.kind == "frame" && meta.codec.starts_with("avc1."),
                    "invalid video format"
                );
                if spec.binding.primary {
                    link.media.consumed(pts);
                }
                index == expected && meta.key_frame == Some(index == 0)
            }
            Kind::Audio => {
                ensure!(
                    meta.kind == "audio"
                        && meta.codec == "opus"
                        && meta.sample_rate == Some(48_000)
                        && meta.channels == Some(2),
                    "invalid audio format"
                );
                index == 0
            }
        };
        if !contiguous {
            return Err(moq_net_v22::Error::Lagged.into());
        }
        if last.is_some_and(|v| pts <= v) {
            break;
        }
        match destination {
            Destination::Http(tx) => {
                // HTTP chunks don't preserve object boundaries.
                let mut record = BytesMut::with_capacity(4 + packet.len());
                record.put_u32(packet.len() as u32);
                record.extend_from_slice(&packet);
                tokio::time::timeout(SLOW_READER, tx.send(record.freeze())).await??;
            }
            Destination::Moq(track) => {
                let frame = frame::Frame::new(frame.timestamp, packet);
                if let Some(group) = downstream.as_mut() {
                    group.write_frame(frame)?;
                } else {
                    downstream = Some(track.append_group(frame)?);
                }
            }
        }
        *last = Some(pts);
        expected += 1;
        if kind == Kind::Audio {
            break;
        }
    }
    if let Some(group) = downstream {
        group.finish()?;
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Header<'a> {
    #[serde(rename = "type")]
    pub(super) kind: &'a str,
    pub(super) version: u32,
    pub(super) instance_id: &'a str,
    pub(super) timestamp_us: &'a str,
    pub(super) codec: &'a str,
    key_frame: Option<bool>,
    pub(super) sample_rate: Option<u32>,
    pub(super) channels: Option<u32>,
}

pub(super) fn header_of(packet: &[u8]) -> Result<Header<'_>> {
    ensure!(packet.len() > 4, "missing media header");
    let len = u32::from_be_bytes(packet[..4].try_into()?) as usize;
    ensure!(
        len <= 4096 && 4 + len < packet.len(),
        "invalid media header length"
    );
    serde_json::from_slice(&packet[4..4 + len]).context("invalid media header")
}
