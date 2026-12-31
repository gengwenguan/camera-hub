use super::{Duration, Instant};

// One policy per phone. Do not change a shared rendition to accommodate one
// slow viewer; a local phone subscriber has a second veto at the encoder.
const RATES: [u32; 4] = [1_500_000, 900_000, 480_000, 240_000];
#[derive(Default)]
pub(super) struct Policy {
    level: usize,
    bad: u8,
    quiet: Option<Instant>,
    last: Option<Instant>,
    requests: u8,
}
impl Policy {
    pub(super) fn request(&mut self) {
        self.requests = self.requests.saturating_add(1);
    }
    pub(super) fn window(
        &mut self,
        now: Instant,
        exclusive: bool,
        (skipped, late, sent): (u64, u64, u64),
    ) -> Option<u32> {
        let old = self.level;
        if !exclusive {
            *self = Self::default();
        } else {
            let congested =
                skipped > 0 || (late >= 3 && late >= sent.div_ceil(4)) || self.requests > 0;
            self.requests = 0;
            if congested {
                self.quiet = Some(now);
                self.bad = self.bad.saturating_add(1);
                if self.bad >= 2 && self.last.is_none_or(|t| now - t >= Duration::from_secs(1)) {
                    self.level = (self.level + 1).min(RATES.len() - 1);
                    self.bad = 0;
                    self.last = Some(now);
                }
            } else {
                self.bad = self.bad.saturating_sub(1);
                let quiet = self.quiet.get_or_insert(now);
                if self.level > 0 && sent > 0 && now - *quiet >= Duration::from_secs(3) {
                    self.level -= 1;
                    *quiet = now;
                    self.last = Some(now);
                }
            }
        }
        (old != self.level).then_some(RATES[self.level])
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pressure_must_persist_restores_on_recovery_and_never_changes_shared_stream() {
        let mut p = Policy::default();
        let t = Instant::now();
        let at = |ms| t + Duration::from_millis(ms);
        p.request();
        assert_eq!(p.window(t, true, (0, 0, 20)), None);
        assert_eq!(p.window(at(500), true, (0, 0, 20)), None);
        assert_eq!(p.window(at(1000), true, (1, 0, 20)), None);
        assert_eq!(p.window(at(1500), true, (0, 9, 20)), Some(900_000));
        assert_eq!(p.window(at(2000), true, (1, 15, 20)), None);
        assert_eq!(p.window(at(2500), true, (2, 0, 20)), Some(480_000));
        assert_eq!(p.window(at(5400), true, (0, 0, 20)), None);
        assert_eq!(p.window(at(5500), true, (0, 0, 20)), Some(900_000));
        assert_eq!(p.window(at(6000), false, (30, 10, 10)), Some(1_500_000));
        assert_eq!(p.window(at(6500), false, (30, 10, 10)), None);
    }
}
