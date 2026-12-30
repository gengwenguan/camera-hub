//! Test-only sender ablations. Never compiled into the normal Hub or APK.
//! Every replica still goes through the production QUIC congestion controller.
use super::*;

const COPY_BYTES: usize = 48 * 1024;
const COPY_DEADLINE: Duration = Duration::from_millis(160);
#[path = "datagrams_xor_probe.rs"]
mod xor;
#[path = "datagrams_budget_probe.rs"]
mod budget;

pub(super) fn video_age() -> Duration {
    static VALUE: std::sync::OnceLock<Duration> = std::sync::OnceLock::new();
    *VALUE.get_or_init(|| {
        let age = match std::env::var("CDN_FIXED_AGE_MS").as_deref() {
            Err(_) | Ok("200") => AGE,
            Ok("350") => Duration::from_millis(350),
            _ => panic!("CDN_FIXED_AGE_MS must be 200 or 350"),
        };
        eprintln!("CDN_SENDER_AGE_MS {}", age.as_millis());
        age
    })
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(super) enum Policy {
    #[default]
    Baseline,
    KeyCopy,
    GopGate,
    GuardedCopy,
    Xor12,
    BudgetGate,
}

#[derive(Clone, Default)]
pub(super) struct Probe {
    policy: Policy,
    key: u32,
    parts: [u64; 5],
    complete: bool,
    waiting_key: bool,
    dependent_dropped: bool,
    copies: VecDeque<Stored>,
    copy_bytes: usize,
    copied: bool,
    parity: Option<Stored>,
    budget: budget::Budget,
    stats: [u64; 3], // original packets, replicas, abandoned dependent packets
}

impl Probe {
    pub fn from_env(kind: media::Kind) -> Self {
        let policy = if kind != media::Kind::Video {
            Policy::Baseline
        } else {
            match std::env::var("CDN_FIXED_POLICY").as_deref() {
                Err(_) | Ok("baseline") => Policy::Baseline,
                Ok("key-copy") => Policy::KeyCopy,
                Ok("gop-gate") => Policy::GopGate,
                Ok("guarded-copy") => Policy::GuardedCopy,
                Ok("xor12") => Policy::Xor12,
                Ok("budget-gate") => Policy::BudgetGate,
                _ => panic!("unknown CDN_FIXED_POLICY"),
            }
        };
        Self::new(policy)
    }

    pub(super) fn new(policy: Policy) -> Self {
        let mut probe = Self::default();
        probe.policy = policy;
        probe.waiting_key = true;
        probe
    }

    pub fn active(&self) -> bool {
        self.policy != Policy::Baseline
    }

    fn gate(&self) -> bool {
        matches!(self.policy, Policy::GopGate | Policy::GuardedCopy)
    }

    fn copy(&self) -> bool {
        matches!(self.policy, Policy::KeyCopy | Policy::GuardedCopy)
    }

    pub fn take(
        &mut self,
        cache: &Cache,
        cursor: &mut u64,
        now: Instant,
    ) -> Option<(Stored, bool)> {
        if self.policy == Policy::BudgetGate {
            let packet = self.budget.take(cache, cursor, now)?;
            self.stats[0] += 1;
            return Some((packet, false));
        }
        if cache.key_floor > self.key {
            self.key = cache.key_floor;
            self.parts = [0; 5];
            self.complete = false;
            self.waiting_key = true;
            self.dependent_dropped = false;
            self.copies.clear();
            self.copy_bytes = 0;
            self.copied = false;
            self.parity = None;
        }
        if let Some(p) = self.parity.take()
            && now.saturating_duration_since(p.at) < COPY_DEADLINE
        {
            self.stats[1] += 1;
            return Some((p,true));
        }
        if self.copy() && self.complete && !self.copied {
            while let Some(packet) = self.copies.pop_front() {
                if now.saturating_duration_since(packet.at) < COPY_DEADLINE
                    && cache.queue.iter().any(|p| p.sequence == packet.sequence)
                {
                    self.stats[1] += 1;
                    return Some((packet, true));
                }
            }
            self.copied = true;
        }
        for packet in &cache.queue {
            if packet.sequence < *cursor {
                continue;
            }
            if now.saturating_duration_since(packet.at) >= video_age() {
                continue;
            }
            if packet.sequence != *cursor {
                self.waiting_key = true;
            }
            *cursor = packet.sequence + 1;
            let bytes = &packet.packet.payload;
            let key = bytes[8] == 1;
            let id = (packet.packet.timestamp.value() >> 16) as u32;
            if self.gate() && self.waiting_key && !key {
                self.stats[2] += 1;
                self.dependent_dropped = true;
                continue;
            }
            if key && id == self.key {
                let part = u16::from_be_bytes([bytes[4], bytes[5]]) as usize;
                let count = u16::from_be_bytes([bytes[6], bytes[7]]) as usize;
                let bit = 1 << (part % 64);
                let word = &mut self.parts[part / 64];
                if *word & bit == 0 {
                    *word |= bit;
                    if self.copy()
                        && !self.copied
                        && count * 1000 <= COPY_BYTES
                        && self.copy_bytes + bytes.len() <= COPY_BYTES
                    {
                        self.copy_bytes += bytes.len();
                        self.copies.push_back(packet.clone());
                    }
                }
                self.complete = self
                    .parts
                    .iter()
                    .map(|w| w.count_ones() as usize)
                    .sum::<usize>()
                    == count;
                if self.complete && !self.dependent_dropped {
                    self.waiting_key = false;
                }
            }
            self.stats[0] += 1;
            if self.policy == Policy::Xor12 {
                self.parity = xor::parity(cache, packet, now);
            }
            return Some((packet.clone(), false));
        }
        None
    }
}

impl Drop for Probe {
    fn drop(&mut self) {
        if self.policy == Policy::BudgetGate {
            eprintln!(
                "CDN_BUDGET_PROBE admitted={} rejected={} broken={} fresh_bytes={}",
                self.budget.stats[0], self.budget.stats[1], self.budget.stats[2], self.budget.stats[3]
            );
        }
        if self.active() && self.stats != [0; 3] {
            eprintln!(
                "CDN_SENDER_PROBE {:?} original={} replicas={} abandoned={}",
                self.policy, self.stats[0], self.stats[1], self.stats[2]
            );
        }
    }
}
