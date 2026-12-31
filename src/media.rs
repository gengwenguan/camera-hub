use crate::settings::HubSettingsStore;
use anyhow::{Context, Result, bail};
use chrono::{Duration as ChronoDuration, Utc};
use serde::Serialize;
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Clone, Debug, Serialize)]
pub struct MediaStatus {
    pub device_id: String,
    pub initialized: bool,
    pub recording: bool,
    pub file: String,
    pub bytes: u64,
    pub fragments: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct RecordDay {
    pub date: String,
    pub files: u64,
    pub bytes: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct Recording {
    pub name: String,
    pub size: u64,
    pub modified_epoch: u64,
    pub time: String,
    pub active: bool,
}

#[derive(Clone, Debug)]
struct IndexedRecording {
    size: u64,
    modified_epoch: u64,
}

#[derive(Default)]
struct DeviceRecordingIndex {
    days: BTreeMap<String, BTreeMap<String, IndexedRecording>>,
}

pub struct MediaStore {
    root: PathBuf,
    settings: Arc<HubSettingsStore>,
    recorders: RwLock<BTreeMap<String, Arc<Mutex<DeviceRecorder>>>>,
    index: RwLock<BTreeMap<String, DeviceRecordingIndex>>,
}

impl MediaStore {
    pub fn new(root: PathBuf, settings: Arc<HubSettingsStore>) -> Result<Self> {
        fs::create_dir_all(&root)
            .with_context(|| format!("create media root {}", root.display()))?;
        Ok(Self {
            root,
            settings,
            recorders: RwLock::new(BTreeMap::new()),
            index: RwLock::new(BTreeMap::new()),
        })
    }

    fn device_recorder(&self, device_id: &str) -> Arc<Mutex<DeviceRecorder>> {
        if let Some(existing) = self
            .recorders
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .get(device_id)
            .cloned()
        {
            return existing;
        }
        let mut recorders = self
            .recorders
            .write()
            .unwrap_or_else(|error| error.into_inner());
        recorders
            .entry(device_id.to_owned())
            .or_insert_with(|| Arc::new(Mutex::new(DeviceRecorder::new(self.root.join(device_id)))))
            .clone()
    }

    fn ensure_index_loaded(&self, device_id: &str) {
        if self
            .index
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .contains_key(device_id)
        {
            return;
        }
        let recorder = self.device_recorder(device_id);
        let _guard = recorder.lock().unwrap_or_else(|error| error.into_inner());
        let loaded = scan_device_index(&self.root.join(device_id).join("record"));
        let mut index = self
            .index
            .write()
            .unwrap_or_else(|error| error.into_inner());
        index.entry(device_id.to_owned()).or_insert(loaded);
    }

    fn update_index_entry(&self, device_id: &str, path: &Path, size: u64) {
        let Some((date, name)) = recording_key_from_path(path) else {
            return;
        };
        let modified_epoch = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let mut index = self
            .index
            .write()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(device_index) = index.get_mut(device_id) {
            device_index
                .days
                .entry(date)
                .or_default()
                .insert(
                    name,
                    IndexedRecording {
                        size,
                        modified_epoch,
                    },
                );
        }
    }

    pub fn set_init(&self, device_id: &str, data: &[u8]) -> Result<()> {
        if data.len() < 8 || data.get(4..8) != Some(b"ftyp") {
            bail!("media init does not start with ftyp");
        }
        let recorder = self.device_recorder(device_id);
        let mut recorder = recorder.lock().unwrap_or_else(|error| error.into_inner());
        if recorder.file.is_some() {
            recorder.stop()?;
        }
        recorder.set_init(data);
        Ok(())
    }

    pub fn write_fragment(&self, device_id: &str, data: &[u8]) -> Result<MediaStatus> {
        if data.len() < 8 || data.get(4..8) != Some(b"moof") {
            bail!("media fragment does not start with moof");
        }
        let recorder = self.device_recorder(device_id);
        let settings = self.settings.current();
        let mut recorder = recorder.lock().unwrap_or_else(|error| error.into_inner());
        if settings.record_enabled {
            recorder.write_fragment(data, settings.segment_seconds, true)?;
        } else {
            recorder.stop()?;
        }
        let status = recorder.status(device_id);
        if status.recording {
            self.update_index_entry(device_id, Path::new(&status.file), status.bytes);
        }
        Ok(status)
    }

    pub fn statuses(&self) -> Vec<MediaStatus> {
        let entries: Vec<(String, Arc<Mutex<DeviceRecorder>>)> = self
            .recorders
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .iter()
            .map(|(id, recorder)| (id.clone(), recorder.clone()))
            .collect();
        entries
            .into_iter()
            .map(|(device_id, recorder)| {
                recorder
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .status(&device_id)
            })
            .collect()
    }

    pub fn record_days(&self, device_id: &str) -> Result<Vec<RecordDay>> {
        self.ensure_index_loaded(device_id);
        let index = self
            .index
            .read()
            .unwrap_or_else(|error| error.into_inner());
        let Some(device_index) = index.get(device_id) else {
            return Ok(Vec::new());
        };
        let mut days = device_index
            .days
            .iter()
            .filter(|(_, entries)| !entries.is_empty())
            .map(|(date, entries)| RecordDay {
                date: date.clone(),
                files: entries.len() as u64,
                bytes: entries.values().map(|entry| entry.size).sum(),
            })
            .collect::<Vec<_>>();
        days.sort_by(|left, right| right.date.cmp(&left.date));
        Ok(days)
    }

    pub fn recordings(&self, device_id: &str, date: &str) -> Result<Vec<Recording>> {
        if !valid_date(date) {
            bail!("invalid record date");
        }
        self.ensure_index_loaded(device_id);
        let active = self
            .recorders
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .get(device_id)
            .cloned()
            .and_then(|recorder| {
                let guard = recorder.lock().unwrap_or_else(|error| error.into_inner());
                guard.file.is_some().then(|| guard.current.clone())
            });
        let index = self
            .index
            .read()
            .unwrap_or_else(|error| error.into_inner());
        let Some(day_entries) = index.get(device_id).and_then(|d| d.days.get(date)) else {
            return Ok(Vec::new());
        };
        let mut recordings = day_entries
            .iter()
            .filter_map(|(name, entry)| {
                let path = self.root.join(device_id).join("record").join(date).join(name);
                Some(Recording {
                    time: format!(
                        "{}:{}:{}",
                        name.get(9..11)?,
                        name.get(11..13)?,
                        name.get(13..15)?
                    ),
                    active: active.as_ref().is_some_and(|current| current == &path),
                    name: name.clone(),
                    size: entry.size,
                    modified_epoch: entry.modified_epoch,
                })
            })
            .collect::<Vec<_>>();
        recordings.sort_by(|left, right| right.name.cmp(&left.name));
        Ok(recordings)
    }

    pub fn record_path(&self, device_id: &str, date: &str, name: &str) -> Result<PathBuf> {
        if !valid_device_id(device_id) || !valid_date(date) || !valid_record_file(name, date) {
            bail!("invalid record path");
        }
        Ok(self
            .root
            .join(device_id)
            .join("record")
            .join(date)
            .join(name))
    }

    pub fn clean(&self) -> Result<()> {
        let settings = self.settings.current();
        clean_files(&self.root, settings.retain_days, settings.max_bytes, |path| {
            self.remove_inactive(path)
        })
    }

    fn remove_inactive(&self, path: &Path) -> Option<u64> {
        let device_id = path.strip_prefix(&self.root).ok()?.iter().next()?.to_str()?;
        let recorder = self.device_recorder(device_id);
        // The writer holds this same lock while opening either half of a segment.
        let guard = recorder.lock().unwrap_or_else(|error| error.into_inner());
        let primary = if path.extension().is_some_and(|ext| ext == "idx") {
            path.with_extension("")
        } else {
            path.to_owned()
        };
        if guard.file.is_some() && guard.current == primary {
            return None;
        }
        // A sidecar that was orphaned during scanning may have acquired a primary.
        if path != primary && primary.is_file() {
            return None;
        }
        let removed = remove_pair(path)?;
        if let Some((device_id, date, name)) = recording_device_key_from_path(&self.root, path) {
            let mut index = self.index.write().unwrap_or_else(|error| error.into_inner());
            if let Some(device) = index.get_mut(&device_id)
                && let Some(day) = device.days.get_mut(&date)
            {
                day.remove(&name);
                if day.is_empty() {
                    device.days.remove(&date);
                }
            }
        }
        Some(removed)
    }
}

fn scan_device_index(record_root: &Path) -> DeviceRecordingIndex {
    let mut index = DeviceRecordingIndex::default();
    let Ok(days) = fs::read_dir(record_root) else {
        return index;
    };
    for day in days.flatten() {
        let Ok(file_type) = day.file_type() else {
            continue;
        };
        let date = day.file_name().to_string_lossy().into_owned();
        if !file_type.is_dir() || !valid_date(&date) {
            continue;
        }
        let Ok(entries) = fs::read_dir(day.path()) else {
            continue;
        };
        let mut day_map = BTreeMap::new();
        for entry in entries.flatten() {
            let Ok(entry_type) = entry.file_type() else {
                continue;
            };
            let name = entry.file_name().to_string_lossy().into_owned();
            if !entry_type.is_file() || !valid_recording_name(&name, &date) {
                continue;
            }
            let Ok(metadata) = entry.metadata() else {
                continue;
            };
            let modified_epoch = metadata
                .modified()
                .unwrap_or(UNIX_EPOCH)
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs();
            day_map.insert(
                name,
                IndexedRecording {
                    size: metadata.len(),
                    modified_epoch,
                },
            );
        }
        if !day_map.is_empty() {
            index.days.insert(date, day_map);
        }
    }
    index
}

fn recording_key_from_path(path: &Path) -> Option<(String, String)> {
    let name = path.file_name()?.to_string_lossy().into_owned();
    let date = path.parent()?.file_name()?.to_string_lossy().into_owned();
    if valid_date(&date) && valid_recording_name(&name, &date) {
        Some((date, name))
    } else {
        None
    }
}

fn recording_device_key_from_path(root: &Path, path: &Path) -> Option<(String, String, String)> {
    let rel = path.strip_prefix(root).ok()?;
    let mut parts = rel.iter();
    let device_id = parts.next()?.to_string_lossy().into_owned();
    let record_dir = parts.next()?.to_string_lossy();
    let date = parts.next()?.to_string_lossy().into_owned();
    let name = parts.next()?.to_string_lossy().into_owned();
    if record_dir == "record" && valid_date(&date) && valid_recording_name(&name, &date) {
        Some((device_id, date, name))
    } else {
        None
    }
}

fn valid_device_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value != "."
        && value != ".."
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

fn valid_date(value: &str) -> bool {
    value.len() == 8 && value.bytes().all(|byte| byte.is_ascii_digit())
}

fn valid_recording_name(name: &str, date: &str) -> bool {
    name.get(..8) == Some(date)
        && name.as_bytes().get(8) == Some(&b'_')
        && name
            .as_bytes()
            .get(9..15)
            .is_some_and(|value| value.iter().all(u8::is_ascii_digit))
        && name
            .strip_suffix(".mp4")
            .and_then(|stem| stem.get(15..))
            .is_some_and(|suffix| {
                suffix.is_empty()
                    || suffix.strip_prefix('_').is_some_and(|digits| {
                        !digits.is_empty()
                            && digits.len() <= 6
                            && digits.bytes().all(|byte| byte.is_ascii_digit())
                    })
            })
}

fn valid_record_file(name: &str, date: &str) -> bool {
    valid_recording_name(name, date)
        || name
            .strip_suffix(".idx")
            .is_some_and(|recording| valid_recording_name(recording, date))
}

struct DeviceRecorder {
    root: PathBuf,
    init: Vec<u8>,
    file: Option<BufWriter<File>>,
    index: Option<BufWriter<File>>,
    index_first: bool,
    current: PathBuf,
    bytes: u64,
    fragments: u64,
    started: Instant,
    tfdt_base: BTreeMap<u32, u64>,
    persistent: bool,
}

impl DeviceRecorder {
    fn new(root: PathBuf) -> Self {
        Self {
            root,
            init: Vec::new(),
            file: None,
            index: None,
            index_first: true,
            current: PathBuf::new(),
            bytes: 0,
            fragments: 0,
            started: Instant::now(),
            tfdt_base: BTreeMap::new(),
            persistent: false,
        }
    }

    fn set_init(&mut self, data: &[u8]) {
        self.init.clear();
        self.init.extend_from_slice(data);
    }

    fn write_fragment(
        &mut self,
        data: &[u8],
        segment_seconds: u64,
        persistent: bool,
    ) -> Result<()> {
        if self.init.is_empty() {
            bail!("media init has not been received");
        }
        if self.file.is_some() && self.persistent != persistent {
            self.stop()?;
        }
        if self.file.is_none() || self.started.elapsed() >= Duration::from_secs(segment_seconds) {
            self.roll(persistent)?;
        }

        let mut fragment = data.to_vec();
        let tfdt = rewrite_tfdt(&mut fragment, &mut self.tfdt_base).unwrap_or(0);
        let offset = self.bytes;
        self.file
            .as_mut()
            .context("record file is not open")?
            .write_all(&fragment)?;
        self.file
            .as_mut()
            .context("record file is not open")?
            .flush()?;
        self.bytes = self.bytes.saturating_add(fragment.len() as u64);
        self.fragments = self.fragments.saturating_add(1);

        if let Some(index) = self.index.as_mut() {
            if !self.index_first {
                index.write_all(b",")?;
            }
            write!(index, "[{tfdt},{offset},{}]", fragment.len())?;
            index.flush()?;
            self.index_first = false;
        }
        Ok(())
    }

    fn roll(&mut self, persistent: bool) -> Result<()> {
        self.close_current()?;
        if !self.persistent && !self.current.as_os_str().is_empty() {
            let _ = remove_pair(&self.current);
        }
        let china = Utc::now() + ChronoDuration::hours(8);
        let (directory, name) = if persistent {
            (
                self.root
                    .join("record")
                    .join(china.format("%Y%m%d").to_string()),
                china.format("%Y%m%d_%H%M%S.mp4").to_string(),
            )
        } else {
            (self.root.join("spool"), "ai-live.mp4".to_owned())
        };
        fs::create_dir_all(&directory)?;
        let mut path = directory.join(&name);
        let raw_file = if persistent {
            let stem = name.strip_suffix(".mp4").context("recording name")?;
            let mut opened = None;
            for collision in 0..1000 {
                if collision > 0 {
                    path = directory.join(format!("{stem}_{collision:03}.mp4"));
                }
                if path
                    .with_file_name(format!(
                        "{}.idx",
                        path.file_name().unwrap().to_string_lossy()
                    ))
                    .exists()
                {
                    continue;
                }
                match OpenOptions::new().write(true).create_new(true).open(&path) {
                    Ok(file) => {
                        opened = Some(file);
                        break;
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(error) => return Err(error.into()),
                }
            }
            opened.context("too many recording name collisions")?
        } else {
            File::create(&path)?
        };
        let mut file = BufWriter::with_capacity(64 * 1024, raw_file);
        file.write_all(&self.init)?;
        let index_path = PathBuf::from(format!("{}.idx", path.display()));
        let mut options = OpenOptions::new();
        options.write(true);
        if persistent {
            options.create_new(true);
        } else {
            options.create(true).truncate(true);
        }
        let mut index = BufWriter::new(options.open(index_path)?);
        write!(
            index,
            "{{\"v\":1,\"ts\":90000,\"init\":{},\"frags\":[",
            self.init.len()
        )?;
        index.flush()?;

        self.file = Some(file);
        self.index = Some(index);
        self.index_first = true;
        self.current = path;
        self.bytes = self.init.len() as u64;
        self.fragments = 0;
        self.started = Instant::now();
        self.tfdt_base.clear();
        self.persistent = persistent;
        Ok(())
    }

    fn stop(&mut self) -> Result<()> {
        self.close_current()?;
        if !self.persistent && !self.current.as_os_str().is_empty() {
            let _ = remove_pair(&self.current);
            self.current.clear();
        }
        Ok(())
    }

    fn close_current(&mut self) -> Result<()> {
        if let Some(mut index) = self.index.take() {
            index.write_all(b"]}\n")?;
            index.flush()?;
        }
        if let Some(mut file) = self.file.take() {
            file.flush()?;
        }
        Ok(())
    }

    fn status(&self, device_id: &str) -> MediaStatus {
        MediaStatus {
            device_id: device_id.to_owned(),
            initialized: !self.init.is_empty(),
            recording: self.persistent && self.file.is_some(),
            file: self.current.to_string_lossy().into_owned(),
            bytes: self.bytes,
            fragments: self.fragments,
        }
    }
}

impl Drop for DeviceRecorder {
    fn drop(&mut self) {
        let _ = self.close_current();
    }
}

#[derive(Debug)]
struct StoredFile {
    path: PathBuf,
    size: u64,
    modified: SystemTime,
}

fn clean_files(
    root: &Path,
    retain_days: u64,
    max_bytes: u64,
    remove: impl Fn(&Path) -> Option<u64>,
) -> Result<()> {
    let mut files = Vec::new();
    collect_files(root, &mut files)?;
    let cutoff = SystemTime::now()
        .checked_sub(Duration::from_secs(retain_days.saturating_mul(86_400)))
        .unwrap_or(SystemTime::UNIX_EPOCH);
    for file in &files {
        if file.modified < cutoff {
            let _ = remove(&file.path);
        }
    }

    files.clear();
    collect_files(root, &mut files)?;
    files.sort_by_key(|file| file.modified);
    let mut total = files.iter().map(|file| file.size).sum::<u64>();
    let target = max_bytes.saturating_mul(9) / 10;
    if total <= max_bytes {
        return Ok(());
    }
    for file in files {
        if total <= target {
            break;
        }
        total = total.saturating_sub(remove(&file.path).unwrap_or_default());
    }
    Ok(())
}

fn collect_files(root: &Path, output: &mut Vec<StoredFile>) -> Result<()> {
    let entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    for entry in entries.flatten() {
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let device = entry.path();
        let record = device.join("record");
        if fs::symlink_metadata(&record).is_ok_and(|metadata| metadata.is_dir()) {
            for day in fs::read_dir(&record)?.flatten() {
                let date = day.file_name().to_string_lossy().into_owned();
                if day.file_type()?.is_dir() && valid_date(&date) {
                    collect_owned_files(&day.path(), output, |name| {
                        valid_record_file(name, &date)
                    })?;
                }
            }
        }
        let spool = device.join("spool");
        if fs::symlink_metadata(&spool).is_ok_and(|metadata| metadata.is_dir()) {
            collect_owned_files(&spool, output, |name| {
                matches!(name, "ai-live.mp4" | "ai-live.mp4.idx")
            })?;
        }
    }
    Ok(())
}

fn collect_owned_files(
    root: &Path,
    output: &mut Vec<StoredFile>,
    owned: impl Fn(&str) -> bool,
) -> Result<()> {
    for entry in fs::read_dir(root)?.flatten() {
        if !entry.file_type()?.is_file() || !owned(&entry.file_name().to_string_lossy()) {
            continue;
        }
        let metadata = match entry.metadata() {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        // A segment and its sidecar share one retention date and one deletion.
        let path = entry.path();
        if path.extension().is_some_and(|ext| ext == "idx") && path.with_extension("").is_file() {
            continue;
        }
        let sidecar_size = if path.extension().is_some_and(|ext| ext == "mp4") {
            fs::symlink_metadata(path.with_extension("mp4.idx")).map_or(0, |meta| meta.len())
        } else { 0 };
        output.push(StoredFile {
            path,
            size: metadata.len().saturating_add(sidecar_size),
            modified: metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH),
        });
    }
    Ok(())
}

fn remove_pair(path: &Path) -> Option<u64> {
    let size = fs::symlink_metadata(path)
        .map(|metadata| metadata.len())
        .unwrap_or(0);
    fs::remove_file(path).ok()?;
    let mut removed = size;
    if path.extension().is_some_and(|extension| extension == "mp4") {
        let index = PathBuf::from(format!("{}.idx", path.display()));
        let size = fs::symlink_metadata(&index)
            .map(|metadata| metadata.len())
            .unwrap_or(0);
        if fs::remove_file(index).is_ok() {
            removed = removed.saturating_add(size);
        }
    }
    Some(removed)
}

fn read_u32(data: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_be_bytes(
        data.get(offset..offset + 4)?.try_into().ok()?,
    ))
}

fn read_u64(data: &[u8], offset: usize) -> Option<u64> {
    Some(u64::from_be_bytes(
        data.get(offset..offset + 8)?.try_into().ok()?,
    ))
}

fn box_header(data: &[u8], offset: usize, end: usize) -> Option<(usize, [u8; 4], usize)> {
    let short = read_u32(data, offset)? as usize;
    let kind = data.get(offset + 4..offset + 8)?.try_into().ok()?;
    let (size, header) = if short == 1 {
        (usize::try_from(read_u64(data, offset + 8)?).ok()?, 16)
    } else {
        (short, 8)
    };
    if size < header || offset.checked_add(size)? > end {
        return None;
    }
    Some((size, kind, header))
}

fn rewrite_tfdt(data: &mut [u8], base: &mut BTreeMap<u32, u64>) -> Option<u64> {
    let mut video_tfdt = None;
    let mut position = 0;
    while position + 8 <= data.len() {
        let (size, kind, header) = box_header(data, position, data.len())?;
        if &kind == b"moof" {
            let mut child = position + header;
            let end = position + size;
            while child + 8 <= end {
                let (child_size, child_kind, child_header) = box_header(data, child, end)?;
                if &child_kind == b"traf" {
                    rewrite_traf(
                        data,
                        child + child_header,
                        child + child_size,
                        base,
                        &mut video_tfdt,
                    );
                }
                child += child_size;
            }
        }
        position += size;
    }
    video_tfdt
}

fn rewrite_traf(
    data: &mut [u8],
    start: usize,
    end: usize,
    bases: &mut BTreeMap<u32, u64>,
    video_tfdt: &mut Option<u64>,
) {
    let mut track_id = None;
    let mut position = start;
    while position + 8 <= end {
        let Some((size, kind, header)) = box_header(data, position, end) else {
            return;
        };
        if &kind == b"tfhd" {
            track_id = read_u32(data, position + header + 4);
            break;
        }
        position += size;
    }
    let Some(track_id) = track_id else { return };

    position = start;
    while position + 8 <= end {
        let Some((size, kind, header)) = box_header(data, position, end) else {
            return;
        };
        if &kind == b"tfdt" {
            let Some(&version) = data.get(position + header) else {
                return;
            };
            let value_offset = position + header + 4;
            let original = if version == 1 {
                read_u64(data, value_offset)
            } else {
                read_u32(data, value_offset).map(u64::from)
            };
            let Some(original) = original else { return };
            let anchor = *bases.entry(track_id).or_insert(original);
            let fixed = original.saturating_sub(anchor);
            if version == 1 {
                if let Some(target) = data.get_mut(value_offset..value_offset + 8) {
                    target.copy_from_slice(&fixed.to_be_bytes());
                }
            } else if let Some(target) = data.get_mut(value_offset..value_offset + 4) {
                target.copy_from_slice(&(fixed as u32).to_be_bytes());
            }
            if track_id == 1 && video_tfdt.is_none() {
                *video_tfdt = Some(fixed);
            }
            return;
        }
        position += size;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_fragment(track: u32, tfdt: u64) -> Vec<u8> {
        let mut tfhd = Vec::new();
        tfhd.extend_from_slice(&16u32.to_be_bytes());
        tfhd.extend_from_slice(b"tfhd");
        tfhd.extend_from_slice(&[0, 0, 0, 0]);
        tfhd.extend_from_slice(&track.to_be_bytes());
        let mut tfdt_box = Vec::new();
        tfdt_box.extend_from_slice(&20u32.to_be_bytes());
        tfdt_box.extend_from_slice(b"tfdt");
        tfdt_box.extend_from_slice(&[1, 0, 0, 0]);
        tfdt_box.extend_from_slice(&tfdt.to_be_bytes());
        let traf_size = 8 + tfhd.len() + tfdt_box.len();
        let mut traf = Vec::new();
        traf.extend_from_slice(&(traf_size as u32).to_be_bytes());
        traf.extend_from_slice(b"traf");
        traf.extend_from_slice(&tfhd);
        traf.extend_from_slice(&tfdt_box);
        let moof_size = 8 + traf.len();
        let mut moof = Vec::new();
        moof.extend_from_slice(&(moof_size as u32).to_be_bytes());
        moof.extend_from_slice(b"moof");
        moof.extend_from_slice(&traf);
        moof
    }

    #[test]
    fn rebases_tfdt_per_track() {
        let mut bases = BTreeMap::new();
        let mut first = make_fragment(1, 900_000);
        let mut second = make_fragment(1, 990_000);
        assert_eq!(rewrite_tfdt(&mut first, &mut bases), Some(0));
        assert_eq!(rewrite_tfdt(&mut second, &mut bases), Some(90_000));
    }

    #[test]
    fn quick_restart_does_not_overwrite_recording() {
        let root = std::env::temp_dir().join(format!(
            "camera-hub-roll-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        ));
        let mut recorder = DeviceRecorder::new(root.clone());
        recorder.set_init(b"\0\0\0\x08ftyp");
        recorder.roll(true).unwrap();
        let first = recorder.current.clone();
        recorder.stop().unwrap();
        let original = fs::read(&first).unwrap();
        let original_index = fs::read(format!("{}.idx", first.display())).unwrap();
        recorder.roll(true).unwrap();
        assert_ne!(first, recorder.current);
        assert_eq!(fs::read(&first).unwrap(), original);
        assert_eq!(
            fs::read(format!("{}.idx", first.display())).unwrap(),
            original_index
        );
        let date = recorder
            .current
            .parent()
            .unwrap()
            .file_name()
            .unwrap()
            .to_str()
            .unwrap();
        assert!(valid_recording_name(
            recorder.current.file_name().unwrap().to_str().unwrap(),
            date
        ));
        recorder.stop().unwrap();
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn cleanup_does_not_follow_directory_symlinks() {
        let root = std::env::temp_dir().join(format!(
            "camera-hub-clean-link-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        ));
        let foreign = root.join("foreign/record/20260810");
        fs::create_dir_all(&foreign).unwrap();
        let path = foreign.join("20260810_010203.mp4");
        fs::write(&path, b"preserve").unwrap();
        let media = root.join("media");
        fs::create_dir_all(&media).unwrap();
        std::os::unix::fs::symlink(root.join("foreign"), media.join("front")).unwrap();
        clean_files(&media, 7, 1, remove_pair).unwrap();
        assert_eq!(fs::read(path).unwrap(), b"preserve");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn cleanup_preserves_other_owners_and_unknown_files() {
        let root = std::env::temp_dir().join(format!(
            "camera-hub-clean-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let paths = [
            "front/record/20260810/20260810_010203.mp4",
            "front/record/20260810/20260810_010203.mp4.idx",
            "front/record/20260810/notes.txt",
            "front/snapshot/20260810/20260810_010203.jpg",
            "voice/tts/profiles/default/reference.wav",
            "voice/tts/profiles/default/reference.txt",
            "voice/events.jsonl",
        ];
        for name in paths {
            let path = root.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, b"keep or expire").unwrap();
            File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_times(fs::FileTimes::new().set_modified(UNIX_EPOCH + Duration::from_secs(1)))
                .unwrap();
        }
        clean_files(&root, 7, u64::MAX, remove_pair).unwrap();
        assert!(!root.join(paths[0]).exists());
        assert!(!root.join(paths[1]).exists());
        for name in &paths[2..] {
            assert!(root.join(name).exists(), "deleted foreign file {name}");
        }
        // Non-recording bytes must not count against the recording budget.
        clean_files(&root, 7, 1, remove_pair).unwrap();
        for name in &paths[2..] {
            assert!(
                root.join(name).exists(),
                "budget deleted foreign file {name}"
            );
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn new_init_closes_active_recording() {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "camera-hub-init-reconnect-{}-{nonce}",
            std::process::id()
        ));
        let settings = Arc::new(
            HubSettingsStore::load(
                root.join("hub-settings.json"),
                crate::settings::HubSettings {
                    ai_enabled: false,
                    ai_interval_ms: 1000,
                    ai_threshold: 0.3,
                    ai_min_person_area_ratio: 0.02,
                    ai_min_snapshot_seconds: 10,
                    ai_snapshot_max_count: 500,
                    ai_snapshot_quality: 95,
                    segment_seconds: 600,
                    max_bytes: 1024 * 1024,
                    retain_days: 7,
                    record_enabled: true,
                    voice_studio_enabled: true,
                },
            )
            .unwrap(),
        );
        let store = MediaStore::new(root.clone(), settings).unwrap();
        store.set_init("front", b"\0\0\0\x08ftyp").unwrap();
        store.write_fragment("front", b"\0\0\0\x08moof").unwrap();
        assert!(store.statuses()[0].recording);

        store.set_init("front", b"\0\0\0\x08ftyp").unwrap();
        assert!(!store.statuses()[0].recording);

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn lists_record_days_and_files_without_exposing_unexpected_entries() {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "camera-hub-record-list-{}-{nonce}",
            std::process::id()
        ));
        let first = root.join("front/record/20260809");
        let second = root.join("front/record/20260810");
        fs::create_dir_all(&first).unwrap();
        fs::create_dir_all(&second).unwrap();
        fs::write(first.join("20260809_235959.mp4"), [1u8; 3]).unwrap();
        fs::write(second.join("20260810_010203.mp4"), [2u8; 5]).unwrap();
        fs::write(second.join("20260810_040506.mp4"), [3u8; 7]).unwrap();
        fs::write(second.join("20260810_040506.mp4.idx"), b"index").unwrap();
        fs::write(second.join("../ignored.txt"), b"ignored").unwrap();
        let settings = Arc::new(
            HubSettingsStore::load(
                root.join("hub-settings.json"),
                crate::settings::HubSettings {
                    ai_enabled: true,
                    ai_interval_ms: 1000,
                    ai_threshold: 0.3,
                    ai_min_person_area_ratio: 0.02,
                    ai_min_snapshot_seconds: 10,
                    ai_snapshot_max_count: 500,
                    ai_snapshot_quality: 95,
                    segment_seconds: 600,
                    max_bytes: 1024 * 1024 * 1024,
                    retain_days: 7,
                    record_enabled: true,
                    voice_studio_enabled: true,
                },
            )
            .unwrap(),
        );
        let store = MediaStore::new(root.clone(), settings).unwrap();

        let days = store.record_days("front").unwrap();
        assert_eq!(days.len(), 2);
        assert_eq!(days[0].date, "20260810");
        assert_eq!(days[0].files, 2);
        assert_eq!(days[0].bytes, 12);

        let records = store.recordings("front", "20260810").unwrap();
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].name, "20260810_040506.mp4");
        assert_eq!(records[0].time, "04:05:06");
        assert_eq!(records[0].size, 7);
        assert!(!records[0].active);
        assert!(store.recordings("front", "../20260810").is_err());

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn cached_index_tracks_writes_and_cleanup_protects_active_file() {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "camera-hub-index-clean-{}-{nonce}",
            std::process::id()
        ));
        let old_dir = root.join("front/record/20260801");
        fs::create_dir_all(&old_dir).unwrap();
        let old_file = old_dir.join("20260801_000000.mp4");
        fs::write(&old_file, b"old-data").unwrap();
        let empty = old_dir.join("20260801_000001.mp4");
        fs::write(&empty, []).unwrap();
        for path in [&old_file, &empty] {
            File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_times(fs::FileTimes::new().set_modified(UNIX_EPOCH + Duration::from_secs(1)))
                .unwrap();
        }

        let settings = Arc::new(
            HubSettingsStore::load(
                root.join("hub-settings.json"),
                crate::settings::HubSettings {
                    ai_enabled: false,
                    ai_interval_ms: 1000,
                    ai_threshold: 0.3,
                    ai_min_person_area_ratio: 0.02,
                    ai_min_snapshot_seconds: 10,
                    ai_snapshot_max_count: 500,
                    ai_snapshot_quality: 95,
                    segment_seconds: 600,
                    max_bytes: 1024 * 1024,
                    retain_days: 7,
                    record_enabled: true,
                    voice_studio_enabled: true,
                },
            )
            .unwrap(),
        );
        let store = MediaStore::new(root.clone(), settings).unwrap();
        // Hydrate index before writes.
        assert_eq!(store.record_days("front").unwrap().len(), 1);
        store.set_init("front", b"\0\0\0\x08ftyp").unwrap();
        store.write_fragment("front", b"\0\0\0\x08moof").unwrap();
        assert_eq!(store.record_days("front").unwrap().len(), 2);

        store.clean().unwrap();
        assert!(!old_file.exists());
        assert!(!empty.exists());
        assert!(store.recordings("front", "20260801").unwrap().is_empty());
        let days = store.record_days("front").unwrap();
        assert_eq!(days.len(), 1);
        assert_eq!(days[0].files, 1);
        let active_list = store.recordings("front", &days[0].date).unwrap();
        assert_eq!(active_list.len(), 1);
        assert!(active_list[0].active);

        // Rotate after the initial listing. The new pair must survive even a
        // quota too small for either individual segment.
        store.set_init("front", b"\0\0\0\x08ftyp").unwrap();
        let latest = store.write_fragment("front", b"\0\0\0\x08moof").unwrap();
        clean_files(&root, 7, 1, |path| store.remove_inactive(path)).unwrap();
        let latest = Path::new(&latest.file);
        assert!(latest.is_file() && latest.with_extension("mp4.idx").is_file());
        assert_eq!(store.remove_inactive(&latest.with_extension("mp4.idx")), None);
        let list = store.recordings("front", &days[0].date).unwrap();
        assert_eq!(list.len(), 1);
        assert!(list[0].active);
        store.write_fragment("front", b"\0\0\0\x08moof").unwrap();

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn record_path_rejects_traversal_device_id() {
        let root = std::env::temp_dir().join("camera-hub-traversal-test");
        let _ = fs::remove_dir_all(&root);
        let settings = Arc::new(
            HubSettingsStore::load(
                root.join("hub-settings.json"),
                crate::settings::HubSettings {
                    ai_enabled: false,
                    ai_interval_ms: 1000,
                    ai_threshold: 0.3,
                    ai_min_person_area_ratio: 0.02,
                    ai_min_snapshot_seconds: 10,
                    ai_snapshot_max_count: 500,
                    ai_snapshot_quality: 95,
                    segment_seconds: 600,
                    max_bytes: 1024 * 1024,
                    retain_days: 7,
                    record_enabled: true,
                    voice_studio_enabled: true,
                },
            )
            .unwrap(),
        );
        let store = MediaStore::new(root.clone(), settings).unwrap();
        assert!(store.record_path("..", "20261231", "20261231_120000.mp4").is_err());
        assert!(store.record_path("a/b", "20261231", "20261231_120000.mp4").is_err());
        assert!(store.record_path("front", "20261231", "20261231_120000.mp4").is_ok());
        let _ = fs::remove_dir_all(root);
    }
}
