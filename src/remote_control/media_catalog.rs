use super::*;
use media::Kind;

pub(super) const NAME: &str = "catalog";
const MAX_TRACKS: usize = 8;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "lowercase")]
pub(super) enum Transport {
    Stream,
    Datagram,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(super) struct Binding {
    pub name: String,
    pub source_id: String,
    pub transport: Transport,
    pub primary: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub(super) struct Format {
    #[serde(skip_serializing_if = "Option::is_none")]
    codec: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    width: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    height: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Spec {
    pub binding: Binding,
    pub kind: Kind,
}

impl Spec {
    fn packaging(&self) -> &'static str {
        match (self.kind, self.binding.transport) {
            (Kind::Video, Transport::Stream) => "ai-control.screen.v1",
            (Kind::Video, Transport::Datagram) => "ai-control.screen.fragments.v1",
            (Kind::Audio, _) => "ai-control.audio.v1",
        }
    }
}

/// Intersection of explicit media bindings and recognized MSF media descriptors.
/// A malformed update is rejected as a whole; it cannot partially retire tracks.
pub(super) fn validate(
    timescale: Option<u32>,
    tracks: &Value,
    bindings: Vec<Binding>,
    namespace: &str,
) -> Result<BTreeMap<String, (Spec, Format)>> {
    let mut accepted = BTreeMap::new();
    if bindings.is_empty() {
        return Ok(accepted);
    }
    let tracks = tracks
        .as_array()
        .context("missing device media descriptors")?;
    ensure!(
        timescale == Some(1_000_000) && bindings.len() <= MAX_TRACKS,
        "invalid media catalog bounds"
    );
    let mut sources = BTreeMap::new();
    let mut primaries = BTreeMap::new();
    for binding in bindings {
        let name = &binding.name;
        ensure!(
            valid_id(name)
                && valid_id(&binding.source_id)
                && !matches!(
                    name.as_str(),
                    "catalog"
                        | "commands"
                        | "results"
                        | "screenshots"
                        | "drag-moves"
                        | "video-feedback"
                ),
            "invalid public media track"
        );
        let mut matches = tracks.iter().filter(|t| &t["name"] == name);
        let track = matches.next().context("missing media descriptor")?;
        ensure!(matches.next().is_none(), "ambiguous media descriptor");
        ensure!(
            track["namespace"].is_null() || track["namespace"] == namespace,
            "media track outside device namespace"
        );
        ensure!(track["isLive"] == true, "media track must be live");
        let kind = match track["role"].as_str() {
            Some("video") => Kind::Video,
            Some("audio") => Kind::Audio,
            _ => anyhow::bail!("unsupported device media role"),
        };
        let codec = if track["codec"].is_null() {
            None
        } else {
            Some(track["codec"].as_str().context("invalid codec")?.to_owned())
        };
        let size = |field| -> Result<Option<u32>> {
            if track[field].is_null() {
                return Ok(None);
            }
            let size = track[field].as_u64().context("invalid media dimensions")?;
            ensure!((1..=8192).contains(&size), "invalid media dimensions");
            Ok(Some(size as u32))
        };
        let (width, height) = match kind {
            Kind::Video => {
                ensure!(
                    codec.as_ref().is_none_or(|codec| codec
                        .strip_prefix("avc1.")
                        .is_some_and(|suffix| suffix.len() == 6
                            && suffix.bytes().all(|c| c.is_ascii_hexdigit()))),
                    "invalid video codec"
                );
                (size("width")?, size("height")?)
            }
            Kind::Audio => {
                ensure!(
                    codec.as_deref() == Some("opus")
                        && track["samplerate"] == 48000
                        && track["channelConfig"] == "2",
                    "invalid audio codec or layout"
                );
                (None, None)
            }
        };
        let source = sources
            .entry(binding.source_id.clone())
            .or_insert((kind, binding.primary, 0));
        let variant = match binding.transport {
            Transport::Stream => 1,
            Transport::Datagram => 2,
        };
        ensure!(
            source.0 == kind && source.1 == binding.primary && source.2 & variant == 0,
            "inconsistent media source"
        );
        source.2 |= variant;
        if binding.primary
            && let Some(previous) = primaries.insert(kind, binding.source_id.clone())
        {
            ensure!(
                previous == binding.source_id,
                "ambiguous primary media source"
            );
        }
        let name = binding.name.clone();
        let spec = Spec { binding, kind };
        ensure!(
            track["packaging"] == spec.packaging(),
            "unsupported media packaging"
        );
        ensure!(
            accepted
                .insert(
                    name,
                    (
                        spec,
                        Format {
                            codec,
                            width,
                            height
                        }
                    )
                )
                .is_none(),
            "duplicate media track"
        );
    }
    Ok(accepted)
}

pub(super) struct LiveTrack {
    pub spec: Spec,
    pub name: String,
    pub close: watch::Sender<bool>,
    pub slots: Arc<Semaphore>,
    pub packets: Option<Arc<datagrams::Relay>>,
}

#[derive(Clone)]
pub(super) struct Entry {
    pub live: Arc<LiveTrack>,
    format: Format,
}

#[derive(Default)]
pub(super) struct Snapshot {
    pub revision: u64,
    pub entries: BTreeMap<String, Entry>,
}

impl Snapshot {
    pub fn encode(&self) -> Result<Vec<u8>> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Track<'a> {
            name: &'a str,
            source_id: &'a str,
            kind: Kind,
            transport: Transport,
            primary: bool,
            packaging: &'static str,
            #[serde(flatten)]
            format: &'a Format,
        }
        let tracks: Vec<_> = self
            .entries
            .values()
            .map(|entry| {
                let live = &entry.live;
                Track {
                    name: &live.name,
                    source_id: &live.spec.binding.source_id,
                    kind: live.spec.kind,
                    transport: live.spec.binding.transport,
                    primary: live.spec.binding.primary,
                    packaging: live.spec.packaging(),
                    format: &entry.format,
                }
            })
            .collect();
        Ok(serde_json::to_vec(&json!({
            "version": 1,
            "revision": self.revision,
            "timescale": 1_000_000,
            "tracks": tracks,
        }))?)
    }
}

pub(super) struct Registry {
    pub updates: watch::Sender<Arc<Snapshot>>,
    serial: Mutex<u64>,
}

impl Registry {
    pub fn new() -> Self {
        Self {
            updates: watch::channel(Arc::new(Snapshot::default())).0,
            serial: Mutex::new(0),
        }
    }

    pub fn replace(
        &self,
        specs: BTreeMap<String, (Spec, Format)>,
        mut create: impl FnMut(Spec, String) -> LiveTrack,
    ) {
        let mut serial = self.serial.lock().unwrap();
        let previous = self.updates.borrow().clone();
        if specs.len() == previous.entries.len()
            && specs.iter().all(|(name, (spec, format))| {
                previous
                    .entries
                    .get(name)
                    .is_some_and(|entry| entry.live.spec == *spec && entry.format == *format)
            })
        {
            return;
        }
        let entries: BTreeMap<_, _> = specs
            .into_iter()
            .map(|(name, (spec, format))| {
                let live = previous
                    .entries
                    .get(&name)
                    .filter(|entry| entry.live.spec == spec)
                    .map(|entry| entry.live.clone())
                    .unwrap_or_else(|| {
                        *serial += 1;
                        Arc::new(create(spec, format!("m-{serial}")))
                    });
                (name, Entry { live, format })
            })
            .collect();
        let next = Arc::new(Snapshot {
            revision: previous.revision + 1,
            entries,
        });
        self.updates.send_replace(next.clone());
        for (name, entry) in &previous.entries {
            if !next
                .entries
                .get(name)
                .is_some_and(|next| Arc::ptr_eq(&next.live, &entry.live))
            {
                entry.live.close.send_replace(true);
            }
        }
    }
}
