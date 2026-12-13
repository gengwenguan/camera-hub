//! Forward complete MoQ objects as soon as they arrive; never assemble a video AU.
//! A room/track owns one ingress task and one bounded cache, shared by all viewers.
use super::*;
use moq_net_v22::{broadcast, datagram};
use std::collections::VecDeque;
use std::task::{Poll, ready};

const VIDEO_BYTES: usize = 512 * 1024;
const VIDEO_PACKETS: usize = 512;
const AGE: Duration = Duration::from_millis(200);
const AUDIO_AGE: Duration = Duration::from_millis(120);

#[derive(Clone)]
struct Stored {
    sequence: u64,
    at: Instant,
    packet: datagram::Datagram,
}

#[cfg(test)]
#[path = "datagrams_cache_tests.rs"]
mod tests;

#[derive(Default)]
struct Cache {
    queue: VecDeque<Stored>,
    bytes: usize,
    sequence: u64,
    key_floor: u32,
    closed: bool,
}

impl Cache {
    fn clear(&mut self) {
        self.queue.clear();
        self.bytes = 0;
        self.key_floor = 0;
    }
    fn pop(&mut self) {
        if let Some(old) = self.queue.pop_front() {
            self.bytes -= old.packet.payload.len();
        }
    }
    fn prune(&mut self, now: Instant, age: Duration) {
        while self
            .queue
            .front()
            .is_some_and(|p| now.duration_since(p.at) >= age)
        {
            self.pop();
        }
    }
    fn push(&mut self, kind: media::Kind, packet: datagram::Datagram, now: Instant) {
        let (age, packets, bytes) = if kind == media::Kind::Video {
            (AGE, VIDEO_PACKETS, VIDEO_BYTES)
        } else {
            (AUDIO_AGE, 8, 8 * 1000)
        };
        self.prune(now, age);
        if kind == media::Kind::Video {
            let frame = (packet.timestamp.value() >> 16) as u32;
            if frame < self.key_floor {
                return;
            }
            if packet.payload[8] == 1 && frame > self.key_floor {
                self.key_floor = frame;
                self.queue
                    .retain(|p| (p.packet.timestamp.value() >> 16) >= u64::from(frame));
                self.bytes = self.queue.iter().map(|p| p.packet.payload.len()).sum();
            }
        }
        // A duplicate doesn't renew expiry and conflicting bytes never replace an object.
        if self
            .queue
            .iter()
            .any(|p| p.packet.timestamp == packet.timestamp)
        {
            return;
        }
        while self.queue.len() >= packets || self.bytes + packet.payload.len() > bytes {
            self.pop();
        }
        self.sequence += 1;
        self.bytes += packet.payload.len();
        self.queue.push_back(Stored {
            sequence: self.sequence,
            at: now,
            packet,
        });
    }
}

pub(super) struct Relay {
    kind: media::Kind,
    cache: kio::Shared<Cache>,
    demand: watch::Sender<usize>,
    key: Arc<tokio::sync::Notify>,
}

impl Relay {
    pub(super) fn new(
        device: broadcast::Consumer,
        kind: media::Kind,
        instance: String,
        mut closing: watch::Receiver<bool>,
        key: Arc<tokio::sync::Notify>,
    ) -> Arc<Self> {
        let cache = kio::Shared::default();
        let (demand, mut wanted) = watch::channel(0);
        let relay = Arc::new(Self {
            kind,
            cache: cache.clone(),
            demand,
            key,
        });
        tokio::spawn(async move {
            let run = async {
                loop {
                    if wanted.wait_for(|count| *count > 0).await.is_err() {
                        break;
                    }
                    let receive = async {
                        let mut source = device.datagrams(kind.datagram_name())?;
                        source.reserve_receive_buffer(
                            if kind == media::Kind::Video {
                                VIDEO_PACKETS
                            } else {
                                64
                            },
                            if kind == media::Kind::Video {
                                VIDEO_BYTES
                            } else {
                                64 * 1024
                            },
                        );
                        source.set_priority(kind.rank() as i8);
                        let info = source.info().await?;
                        ensure!(
                            info.timescale.is_none(),
                            "media Datagram keys must be unscaled"
                        );
                        let mut cleanup = tokio::time::interval(Duration::from_millis(50));
                        loop {
                            tokio::select! {
                                packet = source.recv() => {
                                    let packet = packet?.context("device Datagram track closed")?;
                                    validate(kind,&packet,&instance)?;
                                    cache.lock().push(kind,packet,Instant::now());
                                }
                                _ = cleanup.tick() => cache.lock().prune(Instant::now(),if kind==media::Kind::Video {AGE} else {AUDIO_AGE}),
                            }
                        }
                        #[allow(unreachable_code)]
                        Ok::<_, anyhow::Error>(())
                    };
                    tokio::select! {
                        stopped = wanted.wait_for(|count| *count == 0) => {
                            if stopped.is_err() {break;}
                        }
                        result = receive => {
                            if let Err(error) = result { tracing::debug!(%error, "room Datagram ingress ended"); }
                            break;
                        }
                    }
                    cache.lock().clear();
                }
            };
            tokio::select! {
                _ = closing.wait_for(|closed| *closed) => (),
                _ = run => (),
            }
            let mut cache = cache.lock();
            cache.clear();
            cache.closed = true;
        });
        relay
    }

    pub(super) fn options(&self) -> datagram::SourceOptions {
        datagram::SourceOptions {
            fresh_rank: self.kind.rank(),
            repair: None,
        }
    }
    fn acquire(self: &Arc<Self>) -> Lease {
        self.demand.send_modify(|count| *count += 1);
        if self.kind == media::Kind::Video {
            self.key.notify_one();
        }
        Lease(self.clone())
    }
}

pub(super) struct Lease(Arc<Relay>);
impl Drop for Lease {
    fn drop(&mut self) {
        self.0.demand.send_modify(|count| *count -= 1);
    }
}

impl datagram::SourceFactory for Relay {
    fn subscribe(&self) -> Box<dyn datagram::Source> {
        Box::new(Reader {
            cache: self.cache.clone(),
            kind: self.kind,
            sequence: self.cache.read().sequence + 1,
        })
    }
}

#[derive(Clone)]
struct Reader {
    cache: kio::Shared<Cache>,
    kind: media::Kind,
    sequence: u64,
}

impl datagram::Source for Reader {
    fn clone_source(&self) -> Box<dyn datagram::Source> {
        Box::new(self.clone())
    }
    fn poll_datagram(
        &mut self,
        waiter: &kio::Waiter,
        max: usize,
        hint: Option<u64>,
    ) -> Poll<moq_net_v22::Result<Option<datagram::Datagram>>> {
        if hint.is_some() {
            return Poll::Ready(Ok(None));
        }
        let now = Instant::now();
        let age = if self.kind == media::Kind::Video {
            AGE
        } else {
            AUDIO_AGE
        };
        let mut selected = None;
        let guard = ready!(self.cache.poll(waiter, |cache| {
            if cache.closed {
                return Poll::Ready(());
            }
            selected = cache
                .queue
                .iter()
                .find(|p| p.sequence >= self.sequence && now.duration_since(p.at) < age)
                .cloned();
            if selected.is_some() {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        }));
        if guard.closed {
            return Poll::Ready(Ok(None));
        }
        drop(guard);
        let packet = selected.expect("ready cache packet");
        self.sequence = packet.sequence + 1;
        if packet.packet.payload.len() > max {
            return Poll::Ready(Err(moq_net_v22::StreamError::FrameTooLarge.into()));
        }
        Poll::Ready(Ok(Some(packet.packet)))
    }
}

pub(super) async fn publish(link: &Link, kind: media::Kind, track: Option<datagram::Producer>) {
    let Some(mut track) = track else {
        return;
    };
    let mut lease = None;
    let mut permit = None;
    loop {
        if track.priority_changed().await.is_some() {
            if lease.is_none() {
                let Ok(slot) = link.media.permit(kind) else {
                    return;
                };
                permit = Some(slot);
                lease = Some(link.media.packets(kind).unwrap().acquire());
            }
        } else {
            lease.take();
            permit.take();
        }
    }
}

fn validate(kind: media::Kind, packet: &datagram::Datagram, instance: &str) -> Result<()> {
    let data = &packet.payload;
    ensure!(
        packet.timestamp.scale().is_none() && data.len() <= 1000,
        "media Datagram bounds"
    );
    if kind == media::Kind::Audio {
        let meta = media::header_of(data)?;
        ensure!(
            meta.kind == "audio"
                && meta.version == 1
                && meta.instance_id == instance
                && meta.codec == "opus"
                && meta.sample_rate == Some(48000)
                && meta.channels == Some(2)
                && meta.timestamp_us.parse::<u64>()? == packet.timestamp.value(),
            "invalid audio Datagram"
        );
        return Ok(());
    }
    ensure!(data.len() > 17, "missing video fragment");
    let frame = u32::from_be_bytes(data[..4].try_into()?);
    let part = u16::from_be_bytes(data[4..6].try_into()?) as usize;
    let count = u16::from_be_bytes(data[6..8].try_into()?) as usize;
    let pts = u64::from_be_bytes(data[9..17].try_into()?);
    ensure!(
        frame > 0
            && part < count
            && data[8] <= 1
            && pts <= 9_007_199_254_740_991
            && (count - 1) * 983 < 256 * 1024
            && part * 983 + data.len() - 17 <= 256 * 1024
            && (part + 1 == count || data.len() == 1000)
            && packet.timestamp.value() == (u64::from(frame) << 16 | part as u64),
        "invalid video fragment"
    );
    Ok(())
}

/// Coalesced per-device requests; authentication is the ordinary room controller token.
pub(super) async fn request_key(
    State(service): State<Arc<RemoteControlService>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<StatusCode, ApiError> {
    let registry = service.registry.lock().unwrap();
    let room = authorized_room(&registry.rooms, &id, &headers)?;
    let link = room.link.as_ref().ok_or(OFFLINE)?;
    if link.media.packets(media::Kind::Video).is_none() {
        return Err(ApiError(StatusCode::NOT_IMPLEMENTED, "media_not_supported"));
    }
    link.media.key.notify_one();
    Ok(StatusCode::NO_CONTENT)
}
