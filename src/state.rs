use crate::ai::AiService;
use crate::aircon::AirconService;
use crate::asset_manager::AssetManager;
use crate::benchmark::BenchmarkRegistry;
use crate::certificates::CertificateService;
use crate::component_manager::ComponentManager;
use crate::config::Config;
use crate::ddns_control::DdnsControl;
use crate::events::EventTimeline;
use crate::flv_live::FlvLive;
use crate::frames::FrameHub;
use crate::http_proxy::HttpProxyService;
use crate::ir_control::IrControl;
use crate::live::LiveStreams;
use crate::media::MediaStore;
use crate::moq_live::MoqLive;
use crate::mux::MediaMuxers;
use crate::qq::QqService;
use crate::settings::HubSettingsStore;
use crate::system::SystemMonitor;
use crate::tv_control::TvControlService;
use crate::voice::VoiceService;
use crate::voice_studio::VoiceStudio;
use crate::webrtc_live::WebRtcRelay;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::RwLock;

const DEVICE_ONLINE_TIMEOUT: Duration = Duration::from_secs(35);

#[derive(Clone, Debug, Default, Deserialize)]
pub struct DeviceHeartbeat {
    #[serde(default)]
    pub firmware: String,
    #[serde(default)]
    pub ipv6: String,
}

struct DeviceEntry {
    heartbeat: DeviceHeartbeat,
    remote: SocketAddr,
    first_seen: SystemTime,
    last_seen: Instant,
}

#[derive(Clone, Debug, Serialize)]
pub struct DeviceSnapshot {
    pub device_id: String,
    pub online: bool,
    pub age_seconds: u64,
    pub first_seen_epoch: u64,
    pub link_generation: u64,
    pub remote: String,
    pub firmware: String,
    pub ipv6: String,
}

pub struct AppState {
    pub config: Config,
    pub benchmark: Arc<BenchmarkRegistry>,
    pub media: Arc<MediaStore>,
    pub flv: Arc<FlvLive>,
    pub live: Arc<LiveStreams>,
    pub frames: Arc<FrameHub>,
    pub muxers: Arc<MediaMuxers>,
    pub moq: Arc<MoqLive>,
    pub qq: Arc<QqService>,
    pub ddns: Arc<DdnsControl>,
    pub certificates: Arc<CertificateService>,
    pub ir: Arc<IrControl>,
    pub aircon: Arc<AirconService>,
    pub http_proxy: Arc<HttpProxyService>,
    pub tv_control: Arc<TvControlService>,
    pub assets: Arc<AssetManager>,
    pub components: Arc<ComponentManager>,
    pub ai: Arc<AiService>,
    pub settings: Arc<HubSettingsStore>,
    pub voice: Arc<VoiceService>,
    pub voice_studio: Arc<VoiceStudio>,
    pub webrtc: Arc<WebRtcRelay>,
    pub system: Arc<SystemMonitor>,
    pub events: Arc<EventTimeline>,
    devices: RwLock<BTreeMap<String, DeviceEntry>>,
    links: RwLock<BTreeMap<String, u64>>,
    next_link: AtomicU64,
    started: Instant,
}

pub struct AppServices {
    pub settings: Arc<HubSettingsStore>,
    pub media: Arc<MediaStore>,
    pub ai: Arc<AiService>,
    pub qq: Arc<QqService>,
    pub ddns: Arc<DdnsControl>,
    pub certificates: Arc<CertificateService>,
    pub ir: Arc<IrControl>,
    pub aircon: Arc<AirconService>,
    pub http_proxy: Arc<HttpProxyService>,
    pub tv_control: Arc<TvControlService>,
    pub assets: Arc<AssetManager>,
    pub components: Arc<ComponentManager>,
    pub voice: Arc<VoiceService>,
    pub voice_studio: Arc<VoiceStudio>,
    pub frames: Arc<FrameHub>,
    pub system: Arc<SystemMonitor>,
    pub events: Arc<EventTimeline>,
}

impl AppState {
    pub fn new(config: Config, services: AppServices) -> Self {
        let AppServices {
            settings,
            media,
            ai,
            qq,
            ddns,
            certificates,
            ir,
            aircon,
            http_proxy,
            tv_control,
            assets,
            components,
            voice,
            voice_studio,
            frames,
            system,
            events,
        } = services;
        let benchmark = Arc::new(BenchmarkRegistry::default());
        let live = Arc::new(LiveStreams::default());
        let moq = MoqLive::start(&config, frames.clone());
        Self {
            config,
            benchmark: benchmark.clone(),
            media: media.clone(),
            flv: Arc::new(FlvLive::new(benchmark.clone())),
            live: live.clone(),
            webrtc: Arc::new(WebRtcRelay::new(frames.clone(), benchmark.clone())),
            muxers: Arc::new(MediaMuxers::new(frames.clone(), media, live)),
            moq,
            qq,
            ddns,
            certificates,
            ir,
            aircon,
            http_proxy,
            tv_control,
            assets,
            components,
            frames,
            ai,
            settings,
            voice,
            voice_studio,
            system,
            events,
            devices: RwLock::new(BTreeMap::new()),
            links: RwLock::new(BTreeMap::new()),
            next_link: AtomicU64::new(1),
            started: Instant::now(),
        }
    }

    pub async fn begin_link(&self, device_id: &str) -> u64 {
        let generation = self.next_link.fetch_add(1, Ordering::Relaxed);
        self.links
            .write()
            .await
            .insert(device_id.to_owned(), generation);
        generation
    }

    pub async fn link_is_current(&self, device_id: &str, generation: u64) -> bool {
        self.links.read().await.get(device_id) == Some(&generation)
    }

    pub async fn heartbeat(&self, device_id: &str, heartbeat: DeviceHeartbeat, remote: SocketAddr) {
        let mut devices = self.devices.write().await;
        match devices.get_mut(device_id) {
            Some(entry) => {
                entry.heartbeat = heartbeat;
                entry.remote = remote;
                entry.last_seen = Instant::now();
            }
            None => {
                devices.insert(
                    device_id.to_owned(),
                    DeviceEntry {
                        heartbeat,
                        remote,
                        first_seen: SystemTime::now(),
                        last_seen: Instant::now(),
                    },
                );
            }
        }
    }

    pub async fn has_device(&self, device_id: &str) -> bool {
        self.devices.read().await.contains_key(device_id)
    }

    pub async fn device_count(&self) -> usize {
        self.devices.read().await.len()
    }

    pub async fn devices(&self) -> Vec<DeviceSnapshot> {
        let links = self.links.read().await.clone();
        self.devices
            .read()
            .await
            .iter()
            .map(|(device_id, entry)| {
                let age = entry.last_seen.elapsed();
                DeviceSnapshot {
                    device_id: device_id.clone(),
                    online: age <= DEVICE_ONLINE_TIMEOUT,
                    age_seconds: age.as_secs(),
                    first_seen_epoch: entry
                        .first_seen
                        .duration_since(UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_secs(),
                    link_generation: links.get(device_id).copied().unwrap_or(0),
                    remote: entry.remote.to_string(),
                    firmware: entry.heartbeat.firmware.clone(),
                    ipv6: entry.heartbeat.ipv6.clone(),
                }
            })
            .collect()
    }

    pub fn uptime_seconds(&self) -> u64 {
        self.started.elapsed().as_secs()
    }
}
