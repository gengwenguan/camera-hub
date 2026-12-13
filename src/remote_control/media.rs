use super::*;
use axum::body::Body;
use axum::http::Method;
use bytes::{BufMut, Bytes, BytesMut};
use futures_util::stream;
use moq_net_v22::{StreamError, Timescale, broadcast, frame, group, track};
use std::convert::Infallible;

const FIRST_PACKET: Duration = Duration::from_secs(4);
const SLOW_READER: Duration = Duration::from_millis(750);
const VIEWERS_PER_TRACK: usize = 4;
const VIDEO_FORMAT: &str = "ai-control.screen.v1";
const AUDIO_FORMAT: &str = "ai-control.audio.v1";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Video,
    Audio,
}

impl Kind {
    pub(super) fn datagram_name(self) -> &'static str {
        match self {
            Self::Video => "video-datagram",
            Self::Audio => "audio-datagram",
        }
    }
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

#[derive(Default, Clone, Copy)]
pub(super) struct Capabilities {
    pub video: bool,
    audio: bool,
    video_datagram: bool,
    audio_datagram: bool,
}

impl Capabilities {
    pub fn from_catalog(timescale: Option<u32>, tracks: &Value, namespace: &str) -> Self {
        let mut caps = Self::default();
        if timescale != Some(1_000_000) {
            return caps;
        }
        for track in tracks.as_array().into_iter().flatten() {
            if !track["namespace"].is_null() && track["namespace"].as_str() != Some(namespace) {
                continue;
            }
            match (track["name"].as_str(), track["packaging"].as_str()) {
                (Some("video-datagram"), Some("ai-control.screen.fragments.v1")) => {
                    caps.video_datagram = true
                }
                (Some("audio-datagram"), Some(AUDIO_FORMAT)) => {
                    caps.audio_datagram |= track["codec"] == "opus"
                }
                (Some("video"), Some(VIDEO_FORMAT)) => {
                    // The phone only knows the codec profile after encoding its first IDR.
                    caps.video |= track["codec"].is_null()
                        || track["codec"]
                            .as_str()
                            .is_some_and(|c| c.starts_with("avc1."));
                }
                (Some("audio"), Some(AUDIO_FORMAT)) => caps.audio |= track["codec"] == "opus",
                _ => (),
            }
        }
        caps
    }
}

pub(super) struct Media {
    video_packets: Option<Arc<datagrams::Relay>>,
    audio_packets: Option<Arc<datagrams::Relay>>,
    pub(super) key: Arc<tokio::sync::Notify>,
    device: broadcast::Consumer,
    caps: Capabilities,
    progress: watch::Sender<Option<u64>>,
    video_slots: Arc<Semaphore>,
    audio_slots: Arc<Semaphore>,
}

impl Media {
    pub fn new(
        device: broadcast::Consumer,
        caps: Capabilities,
        progress: watch::Sender<Option<u64>>,
        instance: &str,
        closing: watch::Receiver<bool>,
        key: Arc<tokio::sync::Notify>,
    ) -> Self {
        Self {
            video_packets: (caps.video && caps.video_datagram).then(|| {
                datagrams::Relay::new(
                    device.clone(),
                    Kind::Video,
                    instance.into(),
                    closing.clone(),
                    key.clone(),
                )
            }),
            audio_packets: (caps.audio && caps.audio_datagram).then(|| {
                datagrams::Relay::new(
                    device.clone(),
                    Kind::Audio,
                    instance.into(),
                    closing,
                    key.clone(),
                )
            }),
            key,
            device,
            caps,
            progress,
            video_slots: Arc::new(Semaphore::new(VIEWERS_PER_TRACK)),
            audio_slots: Arc::new(Semaphore::new(VIEWERS_PER_TRACK)),
        }
    }

    pub fn has(&self, kind: Kind) -> bool {
        match kind {
            Kind::Video => self.caps.video,
            Kind::Audio => self.caps.audio,
        }
    }

    pub(super) fn packets(&self, kind: Kind) -> Option<&Arc<datagrams::Relay>> {
        match kind {
            Kind::Video => self.video_packets.as_ref(),
            Kind::Audio => self.audio_packets.as_ref(),
        }
    }
    pub(super) fn supports_packets(&self) -> bool {
        self.video_packets.is_some() && (!self.caps.audio || self.audio_packets.is_some())
    }
    pub(super) fn permit(&self, kind: Kind) -> Result<OwnedSemaphorePermit, ApiError> {
        let slots = match kind {
            Kind::Video => &self.video_slots,
            Kind::Audio => &self.audio_slots,
        };
        slots
            .clone()
            .try_acquire_owned()
            .map_err(|_| ApiError(StatusCode::TOO_MANY_REQUESTS, "media_viewer_limit"))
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
        let link = room.link.as_ref().ok_or(OFFLINE)?;
        (link.clone(), link.close.subscribe())
    };
    if !link.media.has(kind) {
        return Err(ApiError(StatusCode::NOT_IMPLEMENTED, "media_not_supported"));
    }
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
    let permit = link.media.permit(kind)?;
    let (tx, mut rx) = mpsc::channel::<Bytes>(2);
    let mut retired = closing.clone();
    tokio::spawn(async move {
        let _permit = permit;
        let mut last = None;
        tokio::select! {
            biased;
            _ = retired.wait_for(|v| *v) => (),
            _ = tx.closed() => (),
            result = relay(kind, &link, Destination::Http(&tx), &mut last) => {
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

pub(super) async fn publish(kind: Kind, link: &Link, downstream: Option<track::Producer>) {
    let Some(downstream) = downstream else { return };
    let mut demand = downstream.demand();
    let mut last = None;
    while let Ok(wanted) = demand.wanted_changed().await {
        if !wanted {
            continue;
        }
        let Ok(_permit) = link.media.permit(kind) else {
            return;
        };
        tokio::select! {
            result = demand.wanted_changed() => {
                if !matches!(result, Ok(false)) { return; }
            }
            result = relay(kind, link, Destination::Moq(&downstream), &mut last) => {
                if let Err(error) = result {
                    tracing::debug!(track = kind.name(), %error, "room viewer track ended");
                }
                return;
            }
        }
    }
}

async fn relay(
    kind: Kind,
    link: &Link,
    destination: Destination<'_>,
    last: &mut Option<u64>,
) -> Result<()> {
    let track = link.media.device.track(kind.name())?;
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
                match forward_group(kind, link, &mut group, last, &destination).await {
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
    kind: Kind,
    link: &Link,
    group: &mut group::Consumer,
    last: &mut Option<u64>,
    destination: &Destination<'_>,
) -> Result<()> {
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
                link.media.consumed(pts);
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
