//! Test-only whole-AU admission, without copying or changing the shared ingress.
//! Source handoffs measure opportunities to send, NOT acknowledged path capacity.
use super::*;

const WINDOW: Duration = Duration::from_millis(250);
const LOCAL_DEADLINE: Duration = Duration::from_millis(140);

#[derive(Clone, Default)]
pub(super) struct Budget {
    key: u32,
    frame: u32,
    part: u16,
    count: u16,
    broken: bool,
    first: Option<Instant>,
    sent: VecDeque<(Instant, usize)>,
    pub stats: [u64; 4], // admitted AUs, rejected AUs, broken chains, fresh bytes
}

impl Budget {
    fn rate(&mut self, now: Instant) -> Option<f64> {
        while self
            .sent
            .front()
            .is_some_and(|(at, _)| now.saturating_duration_since(*at) > WINDOW)
        {
            self.sent.pop_front();
        }
        if self.sent.is_empty() {
            self.first = None;
            return None; // A new GOP must be allowed to probe again after an idle interval.
        }
        let elapsed = now.saturating_duration_since(self.first?).min(WINDOW);
        if elapsed < Duration::from_millis(50) {
            return None; // Bootstrap the first IDR; do not invent a configured link rate.
        }
        Some(self.sent.iter().map(|(_, n)| *n).sum::<usize>() as f64 / elapsed.as_secs_f64() * 0.8)
    }

    fn fits(bytes: usize, age: Duration, rate: Option<f64>) -> bool {
        age < LOCAL_DEADLINE
            && rate.is_none_or(|rate| bytes as f64 <= rate * (LOCAL_DEADLINE - age).as_secs_f64())
    }

    fn break_chain(&mut self) {
        if !self.broken {
            self.stats[2] += 1;
        }
        self.broken = true;
        self.count = 0;
    }

    pub fn take(&mut self, cache: &Cache, cursor: &mut u64, now: Instant) -> Option<Stored> {
        if cache.key_floor > self.key {
            self.key = cache.key_floor;
            self.frame = self.key;
            self.part = 0;
            self.count = 0;
            self.broken = false;
        }
        if self.key == 0 || self.broken {
            return None;
        }
        if self.count == 0 {
            let first = cache
                .queue
                .iter()
                .find(|p| (p.packet.timestamp.value() >> 16) == u64::from(self.frame));
            let Some(first) = first else {
                // A later P frame cannot restart a missing reference chain.
                if cache.queue.iter().any(|p| {
                    (p.packet.timestamp.value() >> 16) > u64::from(self.frame)
                        && now.saturating_duration_since(p.at) >= LOCAL_DEADLINE
                }) {
                    self.break_chain();
                }
                return None;
            };
            let meta = &first.packet.payload;
            let count = u16::from_be_bytes([meta[6], meta[7]]);
            let mut bytes = 0;
            let mut parts = 0;
            let mut oldest = first.at;
            for p in cache
                .queue
                .iter()
                .filter(|p| (p.packet.timestamp.value() >> 16) == u64::from(self.frame))
            {
                if p.packet.payload[6..17] != meta[6..17] {
                    self.break_chain();
                    return None;
                }
                oldest = oldest.min(p.at);
                bytes += p.packet.payload.len();
                parts += 1;
            }
            let age = now.saturating_duration_since(oldest);
            if age >= LOCAL_DEADLINE {
                self.stats[1] += 1;
                self.break_chain();
                return None;
            }
            if parts != usize::from(count) {
                return None; // Cache notification wakes us when the remaining pieces arrive.
            }
            let rate = self.rate(now);
            if !Self::fits(bytes, age, rate) {
                self.stats[1] += 1;
                self.break_chain();
                return None;
            }
            self.count = count;
            self.part = 0;
            self.stats[0] += 1;
        }
        let id = u64::from(self.frame) << 16 | u64::from(self.part);
        let Some(packet) = cache.queue.iter().find(|p| {
            p.packet.timestamp.value() == id && now.saturating_duration_since(p.at) < LOCAL_DEADLINE
        }) else {
            // Never continue a partially handed-off reference frame after local expiry.
            self.break_chain();
            return None;
        };
        *cursor = (*cursor).max(packet.sequence + 1);
        self.first.get_or_insert(now);
        if self.sent.len() == VIDEO_PACKETS {
            self.sent.pop_front();
        }
        self.sent.push_back((now, packet.packet.payload.len()));
        self.stats[3] += packet.packet.payload.len() as u64;
        self.part += 1;
        if self.part == self.count {
            self.count = 0;
            self.frame += 1;
        }
        Some(packet.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote_control::datagrams::tests::fragment;

    #[test]
    fn admission_uses_whole_frame_bytes_and_remaining_deadline() {
        assert!(Budget::fits(20_000, Duration::ZERO, Some(200_000.0)));
        assert!(!Budget::fits(
            20_000,
            Duration::from_millis(50),
            Some(200_000.0)
        ));
        assert!(!Budget::fits(1, LOCAL_DEADLINE, None));
    }

    #[test]
    fn complete_reordered_key_precedes_deltas_and_shares_original_bytes() {
        let now = Instant::now();
        let mut cache = Cache::default();
        cache.push(media::Kind::Video, fragment(1, 1, 2, true), now);
        cache.push(media::Kind::Video, fragment(2, 0, 1, false), now);
        let mut one = Budget::default();
        let mut cursor = 1;
        assert!(one.take(&cache, &mut cursor, now).is_none());
        cache.push(media::Kind::Video, fragment(1, 0, 2, true), now);
        for id in [1 << 16, (1 << 16) | 1, 2 << 16] {
            let p = one.take(&cache, &mut cursor, now).unwrap();
            assert_eq!(p.packet.timestamp.value(), id);
            let original = cache
                .queue
                .iter()
                .find(|p| p.packet.timestamp.value() == id)
                .unwrap();
            assert_eq!(p.packet.payload.as_ptr(), original.packet.payload.as_ptr());
        }
        assert_eq!(cursor, 4);
        assert_eq!(cache.queue.len(), 3);
        assert!(one.take(&cache, &mut cursor, now).is_none());
    }

    #[test]
    fn partial_expiry_breaks_only_slow_viewer_until_new_key() {
        let now = Instant::now();
        let mut cache = Cache::default();
        for part in 0..2 {
            cache.push(media::Kind::Video, fragment(1, part, 2, true), now);
        }
        let mut fast = Budget::default();
        let mut slow = Budget::default();
        let (mut a, mut b) = (1, 1);
        slow.take(&cache, &mut b, now).unwrap();
        assert!(slow.take(&cache, &mut b, now + LOCAL_DEADLINE).is_none());
        fast.take(&cache, &mut a, now).unwrap();
        fast.take(&cache, &mut a, now).unwrap();
        cache.push(media::Kind::Video, fragment(2, 0, 1, false), now);
        assert!(slow.take(&cache, &mut b, now).is_none());
        assert!(fast.take(&cache, &mut a, now).is_some());
        let next = now + WINDOW + Duration::from_millis(1);
        cache.push(media::Kind::Video, fragment(3, 0, 1, true), next);
        assert!(
            slow.take(&cache, &mut b, next).is_some(),
            "idle budget must recover"
        );
        assert_eq!(fast.stats[2], 0);
    }

    #[test]
    fn missing_reference_waits_for_reordering_then_stops_the_gop() {
        let now = Instant::now();
        let mut cache = Cache::default();
        cache.push(media::Kind::Video, fragment(1, 0, 1, true), now);
        let mut probe = Budget::default();
        let mut cursor = 1;
        probe.take(&cache, &mut cursor, now).unwrap();
        cache.push(media::Kind::Video, fragment(3, 0, 1, false), now);
        assert!(probe.take(&cache, &mut cursor, now).is_none());
        assert!(!probe.broken, "a reordered reference may still arrive");
        assert!(
            probe
                .take(&cache, &mut cursor, now + LOCAL_DEADLINE)
                .is_none()
        );
        assert!(
            probe.broken,
            "later P frames cannot replace the missing reference"
        );
        assert_eq!(cursor, 2);
    }

    #[test]
    fn real_reader_keeps_reordered_originals_eligible_for_repair() {
        use datagram::Source;
        let now = Instant::now();
        let cache = kio::Shared::new(Cache::default());
        for part in [1, 0] {
            cache
                .lock()
                .push(media::Kind::Video, fragment(1, part, 2, true), now);
        }
        let mut reader = Reader {
            cache,
            gop_prefix_probe: false,
            probe: experiments::Probe::new(experiments::Policy::BudgetGate),
            pressure: Default::default(),
            kind: media::Kind::Video,
            start: 1,
            sequence: 1,
            retries: BTreeMap::new(),
        };
        for id in [1 << 16, (1 << 16) | 1] {
            let result = reader.poll_datagram(&kio::Waiter::noop(), 1000, None);
            assert!(matches!(result, Poll::Ready(Ok(Some(p))) if p.timestamp.value() == id));
        }
        assert_eq!(reader.sequence, 3);
        assert!(reader.repair(1 << 16, 1000, now).is_some());
        assert!(reader.repair((1 << 16) | 1, 1000, now).is_some());
    }
}
