//! Proactive deduplicated operational alerting routed to EventTimeline and QQ Bot.
use crate::certificates::CertAlertCandidate;
use crate::qq::QqNotifyRequest;
use crate::state::{AppState, DeviceSnapshot};
use crate::system::{BatteryStatus, DiskStatus};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::time::sleep;
use tracing::{info, warn};

pub const DEFAULT_COOLDOWN: Duration = Duration::from_secs(1800);
const POLL_INTERVAL: Duration = Duration::from_secs(30);
const CAMERA_OFFLINE_THRESHOLD_SECS: u64 = 60;
const CERT_EXPIRY_ALERT_WINDOW_SECS: u64 = 14 * 86_400;
const HOST_OVERHEAT_C: f32 = 44.0;
const DISK_LOW_PERCENT: f64 = 10.0;
const PHONE_DEGRADED_POLLS: u32 = 2;

#[derive(Clone, Debug)]
pub struct PhoneRoomHealth {
    pub room: String,
    pub online: bool,
    pub has_video: bool,
    pub has_actions: bool,
}

pub type PhoneHealthProbe = Arc<dyn Fn() -> Vec<PhoneRoomHealth> + Send + Sync>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingAlert {
    pub key: String,
    pub severity: &'static str,
    pub source: String,
    pub kind: &'static str,
    pub message: String,
}

pub struct OpsAlertTracker {
    cooldown: Duration,
    last_sent: BTreeMap<String, Instant>,
    active_keys: BTreeSet<String>,
    seen_camera_boot: BTreeMap<String, u64>,
    phone_degraded_streaks: BTreeMap<String, u32>,
}

impl OpsAlertTracker {
    pub fn new(cooldown: Duration) -> Self {
        Self {
            cooldown,
            last_sent: BTreeMap::new(),
            active_keys: BTreeSet::new(),
            seen_camera_boot: BTreeMap::new(),
            phone_degraded_streaks: BTreeMap::new(),
        }
    }

    pub fn evaluate(
        &mut self,
        now: Instant,
        now_epoch: u64,
        devices: &[DeviceSnapshot],
        phones: &[PhoneRoomHealth],
        certs: &[CertAlertCandidate],
        battery: &BatteryStatus,
        disk: &DiskStatus,
    ) -> Vec<PendingAlert> {
        let mut conditions = Vec::<PendingAlert>::new();

        // 1. Camera offline >60s or restart detected via link_generation change.
        for device in devices {
            if device.online {
                if let Some(prev_gen) = self
                    .seen_camera_boot
                    .insert(device.device_id.clone(), device.link_generation)
                    && prev_gen > 0
                    && device.link_generation > prev_gen
                {
                    conditions.push(PendingAlert {
                        key: format!("camera_restarted:{}", device.device_id),
                        severity: "warn",
                        source: device.device_id.clone(),
                        kind: "camera_restarted",
                        message: format!(
                            "摄像头 {} 发生了重新连接或看门狗重启",
                            device.device_id
                        ),
                    });
                }
            } else if device.age_seconds >= CAMERA_OFFLINE_THRESHOLD_SECS {
                conditions.push(PendingAlert {
                    key: format!("camera_offline:{}", device.device_id),
                    severity: "error",
                    source: device.device_id.clone(),
                    kind: "camera_offline",
                    message: format!(
                        "摄像头 {} 已断流 {} 秒",
                        device.device_id, device.age_seconds
                    ),
                });
            }
        }

        // 2. Phone online but missing video capture or control capabilities for >=2 consecutive polls.
        let mut online_rooms = BTreeSet::new();
        for phone in phones {
            if !phone.online {
                self.phone_degraded_streaks.remove(&phone.room);
                continue;
            }
            online_rooms.insert(phone.room.clone());
            if !phone.has_video || !phone.has_actions {
                let streak = self
                    .phone_degraded_streaks
                    .entry(phone.room.clone())
                    .or_insert(0);
                *streak = streak.saturating_add(1);
                if *streak >= PHONE_DEGRADED_POLLS {
                    let mut missing = Vec::new();
                    if !phone.has_actions {
                        missing.push("无障碍控制");
                    }
                    if !phone.has_video {
                        missing.push("录屏画面");
                    }
                    conditions.push(PendingAlert {
                        key: format!("phone_permission_degraded:{}", phone.room),
                        severity: "warn",
                        source: phone.room.clone(),
                        kind: "phone_permission_degraded",
                        message: format!(
                            "手机 {} 在线但缺少权限或能力：{}",
                            phone.room,
                            missing.join("、")
                        ),
                    });
                }
            } else {
                self.phone_degraded_streaks.remove(&phone.room);
            }
        }
        self.phone_degraded_streaks
            .retain(|room, _| online_rooms.contains(room));

        // 3. Certificate expiring in <14 days with renewal failures.
        for cert in certs {
            if cert.not_after_epoch > 0 && cert.consecutive_failures >= 1 {
                let remaining = cert.not_after_epoch.saturating_sub(now_epoch);
                if remaining < CERT_EXPIRY_ALERT_WINDOW_SECS {
                    let days = remaining / 86_400;
                    let detail = cert
                        .last_error
                        .as_deref()
                        .filter(|msg| !msg.trim().is_empty())
                        .map(|msg| format!("（{}）", msg.trim()))
                        .unwrap_or_default();
                    conditions.push(PendingAlert {
                        key: format!("cert_expiry_risk:{}", cert.domain),
                        severity: "error",
                        source: cert.domain.clone(),
                        kind: "cert_expiry_risk",
                        message: format!(
                            "证书 {} 剩余约 {} 天且续期连续失败 {} 次{}",
                            cert.domain, days, cert.consecutive_failures, detail
                        ),
                    });
                }
            }
        }

        // 4. Host battery over-temperature and low disk space.
        if let Some(temp) = battery.temperature_c
            && temp >= HOST_OVERHEAT_C
        {
            conditions.push(PendingAlert {
                key: "host_overheat".to_owned(),
                severity: "error",
                source: "hub".to_owned(),
                kind: "host_overheat",
                message: format!("Hub 主机电池温度过高：{temp:.1}℃"),
            });
        }
        if disk.valid && disk.total_bytes > 0 {
            let free_pct = disk.available_bytes as f64 / disk.total_bytes as f64 * 100.0;
            if free_pct < DISK_LOW_PERCENT {
                conditions.push(PendingAlert {
                    key: "host_disk_low".to_owned(),
                    severity: "error",
                    source: "hub".to_owned(),
                    kind: "host_disk_low",
                    message: format!("Hub 数据盘剩余空间不足：{free_pct:.1}%"),
                });
            }
        }

        // Deduplicate with cooldown and clear recovered conditions so recurrences alert immediately.
        let current_keys: BTreeSet<String> = conditions.iter().map(|item| item.key.clone()).collect();
        self.active_keys
            .retain(|key| current_keys.contains(key));
        let mut emit = Vec::new();
        for alert in conditions {
            let was_active = self.active_keys.contains(&alert.key);
            let cooled_down = self
                .last_sent
                .get(&alert.key)
                .is_none_or(|at| now.saturating_duration_since(*at) >= self.cooldown);
            if !was_active || cooled_down {
                self.last_sent.insert(alert.key.clone(), now);
                self.active_keys.insert(alert.key.clone());
                emit.push(alert);
            } else {
                self.active_keys.insert(alert.key.clone());
            }
        }
        emit
    }
}

/// Check and arm the running marker file; returns true if the previous shutdown was unclean.
pub fn mark_server_start(marker_path: &Path) -> bool {
    let unclean = marker_path.is_file();
    if let Some(parent) = marker_path.parent()
        && !parent.as_os_str().is_empty()
    {
        let _ = fs::create_dir_all(parent);
    }
    let now_epoch = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let _ = fs::write(marker_path, format!("pid={} epoch={now_epoch}\n", std::process::id()));
    unclean
}

pub fn clear_server_marker(marker_path: &Path) {
    let _ = fs::remove_file(marker_path);
}

pub fn spawn(
    state: Arc<AppState>,
    phone_probe: Option<PhoneHealthProbe>,
    unexpected_restart: bool,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        if unexpected_restart {
            let message = "camera-hub 上次未正常退出，已自动重新启动";
            let alerted = send_qq_best_effort(&state, message).await;
            let events = state.events.clone();
            let _ = tokio::task::spawn_blocking(move || {
                events.record("warn", "hub", "hub_unexpected_restart", message, alerted);
            })
            .await;
        }
        let mut tracker = OpsAlertTracker::new(DEFAULT_COOLDOWN);
        loop {
            sleep(POLL_INTERVAL).await;
            let devices = state.devices().await;
            let phones = phone_probe.as_ref().map_or_else(Vec::new, |probe| probe());
            let certs = state.certificates.alert_candidates();
            let system = state.system.clone();
            let (battery, disk) =
                tokio::task::spawn_blocking(move || (system.battery(), system.disk()))
                    .await
                    .unwrap_or_default();
            let now_epoch = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs();
            let alerts = tracker.evaluate(
                Instant::now(),
                now_epoch,
                &devices,
                &phones,
                &certs,
                &battery,
                &disk,
            );
            for alert in alerts {
                let alerted = send_qq_best_effort(&state, &alert.message).await;
                let events = state.events.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    events.record(
                        alert.severity,
                        &alert.source,
                        alert.kind,
                        alert.message,
                        alerted,
                    );
                })
                .await;
            }
        }
    })
}

async fn send_qq_best_effort(state: &AppState, message: &str) -> bool {
    if !state.qq.status().online {
        return false;
    }
    let content = format!("[Hub 告警] {message}");
    match state
        .qq
        .notify(QqNotifyRequest {
            target: "default".to_owned(),
            content,
        })
        .await
    {
        Ok(_) => {
            info!(message, "sent QQ ops alert");
            true
        }
        Err(error) => {
            warn!(%error, message, "failed to send QQ ops alert");
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn offline_device(id: &str, age_seconds: u64) -> DeviceSnapshot {
        DeviceSnapshot {
            device_id: id.to_owned(),
            online: false,
            age_seconds,
            first_seen_epoch: 100,
            link_generation: 1,
            remote: "[::1]:1".to_owned(),
            firmware: "0.1.0".to_owned(),
            ipv6: String::new(),
        }
    }

    #[test]
    fn covers_all_alert_conditions_and_deduplicates_with_cooldown() {
        let mut tracker = OpsAlertTracker::new(Duration::from_secs(1800));
        let t0 = Instant::now();
        let now_epoch = 1_000_000;
        let devs = vec![offline_device("v831cam", 95)];
        let phones = vec![PhoneRoomHealth {
            room: "k50".to_owned(),
            online: true,
            has_video: false,
            has_actions: true,
        }];
        let certs = vec![CertAlertCandidate {
            domain: "cam.example.com".to_owned(),
            not_after_epoch: now_epoch + 5 * 86_400,
            consecutive_failures: 2,
            last_error: Some("acme timeout".to_owned()),
        }];
        let hot_battery = BatteryStatus {
            valid: true,
            percent: Some(90),
            temperature_c: Some(45.2),
            charging: true,
            plugged: true,
        };
        let low_disk = DiskStatus {
            valid: true,
            total_bytes: 1000,
            available_bytes: 50,
        };

        let first = tracker.evaluate(t0, now_epoch, &devs, &phones, &certs, &hot_battery, &low_disk);
        let kinds: BTreeSet<&str> = first.iter().map(|a| a.kind).collect();
        assert!(kinds.contains("camera_offline"));
        assert!(kinds.contains("cert_expiry_risk"));
        assert!(kinds.contains("host_overheat"));
        assert!(kinds.contains("host_disk_low"));
        assert!(!kinds.contains("phone_permission_degraded")); // Needs 2 consecutive polls

        // Second poll triggers phone degraded alert but deduplicates the already-sent ones.
        let second = tracker.evaluate(
            t0 + Duration::from_secs(30),
            now_epoch + 30,
            &devs,
            &phones,
            &certs,
            &hot_battery,
            &low_disk,
        );
        assert_eq!(second.len(), 1);
        assert_eq!(second[0].kind, "phone_permission_degraded");

        // After cooldown expires, recurring alert fires again.
        let third = tracker.evaluate(
            t0 + Duration::from_secs(1801),
            now_epoch + 1801,
            &devs,
            &phones,
            &certs,
            &hot_battery,
            &low_disk,
        );
        assert!(third.len() >= 4);
    }

    #[test]
    fn unexpected_restart_marker_detects_unclean_exit() {
        let marker = std::env::temp_dir().join(format!(
            "camera-hub-marker-test-{}.marker",
            std::process::id()
        ));
        let _ = fs::remove_file(&marker);
        assert!(!mark_server_start(&marker));
        assert!(mark_server_start(&marker));
        clear_server_marker(&marker);
        assert!(!mark_server_start(&marker));
        clear_server_marker(&marker);
    }

    #[test]
    fn camera_restarted_fires_on_generation_change_and_recovery_resets_alert() {
        let mut tracker = OpsAlertTracker::new(Duration::from_secs(1800));
        let t0 = Instant::now();
        let ok_bat = BatteryStatus::default();
        let ok_disk = DiskStatus::default();
        let dev = |online: bool, age_seconds: u64, generation: u64| {
            vec![DeviceSnapshot {
                device_id: "v831cam".to_owned(),
                online,
                age_seconds,
                first_seen_epoch: 100,
                link_generation: generation,
                remote: "[::1]:1".to_owned(),
                firmware: "0.1.0".to_owned(),
                ipv6: String::new(),
            }]
        };

        assert!(tracker.evaluate(t0, 1000, &dev(true, 0, 1), &[], &[], &ok_bat, &ok_disk).is_empty());
        let restarted = tracker.evaluate(t0 + Duration::from_secs(30), 1030, &dev(true, 0, 2), &[], &[], &ok_bat, &ok_disk);
        assert!(restarted.iter().any(|a| a.kind == "camera_restarted"));

        // Offline -> recover -> offline again inside cooldown should re-alert.
        let off1 = tracker.evaluate(t0 + Duration::from_secs(60), 1060, &dev(false, 90, 2), &[], &[], &ok_bat, &ok_disk);
        assert!(off1.iter().any(|a| a.kind == "camera_offline"));
        assert!(tracker.evaluate(t0 + Duration::from_secs(90), 1090, &dev(true, 0, 2), &[], &[], &ok_bat, &ok_disk).is_empty());
        let off2 = tracker.evaluate(t0 + Duration::from_secs(120), 1120, &dev(false, 90, 2), &[], &[], &ok_bat, &ok_disk);
        assert!(off2.iter().any(|a| a.kind == "camera_offline"));
    }
}
