//! Bounded, persistent operational event timeline across Hub, cameras, phones, and certificates.
use crate::atomic_file;
use anyhow::Result;
use chrono::{Duration as ChronoDuration, Utc};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

pub const MAX_EVENTS: usize = 200;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct HubEvent {
    pub id: u64,
    pub epoch: u64,
    pub time: String,
    pub severity: String,
    pub source: String,
    pub kind: String,
    pub message: String,
    pub alerted_qq: bool,
}

#[derive(Default, Deserialize, Serialize)]
struct StoredTimeline {
    next_id: u64,
    events: VecDeque<HubEvent>,
}

pub struct EventTimeline {
    path: PathBuf,
    inner: Mutex<StoredTimeline>,
}

impl EventTimeline {
    pub fn load(path: PathBuf) -> Arc<Self> {
        let mut stored = fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str::<StoredTimeline>(&text).ok())
            .unwrap_or_default();
        while stored.events.len() > MAX_EVENTS {
            stored.events.pop_front();
        }
        if stored.next_id == 0 {
            stored.next_id = stored.events.back().map_or(1, |event| event.id + 1);
        }
        Arc::new(Self {
            path,
            inner: Mutex::new(stored),
        })
    }

    pub fn record(
        &self,
        severity: &str,
        source: &str,
        kind: &str,
        message: impl Into<String>,
        alerted_qq: bool,
    ) -> HubEvent {
        let now_epoch = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let china = Utc::now() + ChronoDuration::hours(8);
        let time = china.format("%Y-%m-%d %H:%M:%S").to_string();
        let (event, snapshot) = {
            let mut state = self.inner.lock().unwrap_or_else(|error| error.into_inner());
            let id = state.next_id.max(1);
            state.next_id = id + 1;
            let event = HubEvent {
                id,
                epoch: now_epoch,
                time,
                severity: severity.to_owned(),
                source: source.to_owned(),
                kind: kind.to_owned(),
                message: message.into(),
                alerted_qq,
            };
            while state.events.len() >= MAX_EVENTS {
                state.events.pop_front();
            }
            state.events.push_back(event.clone());
            let snapshot = StoredTimeline {
                next_id: state.next_id,
                events: state.events.clone(),
            };
            (event, snapshot)
        };
        let _ = atomic_file::write_json(&self.path, &snapshot);
        event
    }

    pub fn recent(&self, limit: usize) -> Vec<HubEvent> {
        let limit = limit.clamp(1, MAX_EVENTS);
        let state = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        state.events.iter().rev().take(limit).cloned().collect()
    }

    pub fn clear(&self) -> Result<()> {
        let snapshot = {
            let mut state = self.inner.lock().unwrap_or_else(|error| error.into_inner());
            state.events.clear();
            StoredTimeline {
                next_id: state.next_id,
                events: VecDeque::new(),
            }
        };
        atomic_file::write_json(&self.path, &snapshot)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_path(label: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "camera-hub-events-{label}-{}-{}.json",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ))
    }

    #[test]
    fn caps_ring_at_200_and_persists_newest_first() {
        let path = temp_path("cap");
        let timeline = EventTimeline::load(path.clone());
        for i in 0..(MAX_EVENTS + 15) {
            timeline.record("info", "hub", "tick", format!("event-{i}"), false);
        }
        let recent = timeline.recent(MAX_EVENTS);
        assert_eq!(recent.len(), MAX_EVENTS);
        assert_eq!(recent[0].message, format!("event-{}", MAX_EVENTS + 14));
        assert_eq!(recent[MAX_EVENTS - 1].message, "event-15");

        let reloaded = EventTimeline::load(path.clone());
        assert_eq!(reloaded.recent(1)[0].message, recent[0].message);

        reloaded.clear().unwrap();
        assert!(reloaded.recent(10).is_empty());
        let _ = fs::remove_file(path);
    }
}
