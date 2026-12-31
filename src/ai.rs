use crate::config::Config;
use crate::frames::FrameHub;
use crate::h264_sps::{FrameGeometry, parse_sps_dimensions};
use crate::inference_lock::InferenceLock;
use crate::settings::HubSettingsStore;
use crate::system::SystemMonitor;
use anyhow::{Context, Result, bail};
use chrono::{Duration as ChronoDuration, Timelike, Utc};
use ort::session::Session;
use ort::value::TensorRef;
use serde::Serialize;
use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};
use tracing::warn;

const INPUT: usize = 416;
const FRAME_BYTES: usize = INPUT * INPUT * 3;
const MAX_DETECTIONS: usize = 10;
const NMS_IOU_THRESHOLD: f32 = 0.45;
const YOLOX_STRIDES: [usize; 3] = [8, 16, 32];
const H264_AUD_NAL: &[u8] = &[0, 0, 0, 1, 0x09, 0xF0];
const DECODER_READ_TIMEOUT: Duration = Duration::from_secs(4);

#[derive(Clone, Debug)]
struct Detection {
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    confidence: f32,
}

#[derive(Debug)]
struct PersonInference {
    confidence: f32,
    detections: Vec<Detection>,
}

#[derive(Clone, Debug, Serialize)]
pub struct AiStatus {
    pub enabled: bool,
    pub available: bool,
    pub running: bool,
    pub model: String,
    pub interval_ms: u64,
    pub threshold: f32,
    pub min_person_area_ratio: f32,
    pub snapshot_quality: u8,
    pub inference_count: u64,
    pub detection_count: u64,
    pub last_person_count: usize,
    pub snapshot_failure_count: u64,
    pub last_snapshot_error: String,
    pub last_device_id: String,
    pub last_confidence: f32,
    pub last_inference_ms: f64,
    pub last_snapshot: String,
    pub last_error: String,
    pub thermal_throttled: bool,
    pub host_temperature_c: Option<f32>,
    pub persistent_decoder_restarts: u64,
}

pub fn effective_ai_interval_ms(base_ms: u64, temperature_c: Option<f32>) -> (u64, bool) {
    match temperature_c {
        Some(temp) if temp >= 46.0 => (base_ms.saturating_mul(4).max(10_000), true),
        Some(temp) if temp >= 42.0 => (base_ms.saturating_mul(2).max(5_000), true),
        _ => (base_ms, false),
    }
}

pub struct AiService {
    status: Arc<Mutex<AiStatus>>,
    settings: Arc<HubSettingsStore>,
    data_dir: PathBuf,
    cleanup: Arc<Mutex<()>>,
    snapshot_seq: Arc<std::sync::atomic::AtomicU64>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl AiService {
    pub fn start(
        config: &Config,
        settings: Arc<HubSettingsStore>,
        frames: Arc<FrameHub>,
        system: Arc<SystemMonitor>,
    ) -> Result<Arc<Self>> {
        let initial = settings.current();
        let status = Arc::new(Mutex::new(AiStatus {
            enabled: initial.ai_enabled,
            available: false,
            running: false,
            model: config.ai_model.to_string_lossy().into_owned(),
            interval_ms: initial.ai_interval_ms,
            threshold: initial.ai_threshold,
            min_person_area_ratio: initial.ai_min_person_area_ratio,
            snapshot_quality: initial.ai_snapshot_quality,
            inference_count: 0,
            detection_count: 0,
            last_person_count: 0,
            snapshot_failure_count: 0,
            last_snapshot_error: String::new(),
            last_device_id: String::new(),
            last_confidence: 0.0,
            last_inference_ms: 0.0,
            last_snapshot: String::new(),
            last_error: String::new(),
            thermal_throttled: false,
            host_temperature_c: None,
            persistent_decoder_restarts: 0,
        }));
        let stop = Arc::new(AtomicBool::new(false));
        let cleanup = Arc::new(Mutex::new(()));
        let snapshot_seq = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let worker = AiConfig {
            runtime: config.ai_runtime.clone(),
            model: config.ai_model.clone(),
            data_dir: config.data_dir.clone(),
        };
        let thread_status = status.clone();
        let thread_stop = stop.clone();
        let thread_settings = settings.clone();
        let thread_cleanup = cleanup.clone();
        let thread_snapshot_seq = snapshot_seq.clone();
        let thread = Some(
            thread::Builder::new()
                .name("camera-hub-ai".to_owned())
                .spawn(move || {
                    ai_loop(
                        worker,
                        thread_settings,
                        frames,
                        system,
                        thread_status,
                        thread_cleanup,
                        thread_snapshot_seq,
                        thread_stop,
                    )
                })?,
        );
        Ok(Arc::new(Self {
            status,
            settings,
            data_dir: config.data_dir.clone(),
            cleanup,
            snapshot_seq,
            stop,
            thread,
        }))
    }

    pub fn snapshot_seq(&self) -> u64 {
        self.snapshot_seq.load(Ordering::Acquire)
    }

    pub fn status(&self) -> AiStatus {
        self.status
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }

    pub fn clean_snapshots(&self) -> Result<SnapshotCleanup> {
        let _guard = self
            .cleanup
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let settings = self.settings.current();
        clean_all_snapshots(&self.data_dir, settings.ai_snapshot_max_count)
    }
}

impl Drop for AiService {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct AiConfig {
    runtime: PathBuf,
    model: PathBuf,
    data_dir: PathBuf,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct SnapshotCleanup {
    pub removed_files: u64,
    pub removed_bytes: u64,
    pub remaining_files: u64,
}

fn ai_loop(
    config: AiConfig,
    settings: Arc<HubSettingsStore>,
    frames: Arc<FrameHub>,
    system: Arc<SystemMonitor>,
    status: Arc<Mutex<AiStatus>>,
    cleanup: Arc<Mutex<()>>,
    snapshot_seq: Arc<std::sync::atomic::AtomicU64>,
    stop: Arc<AtomicBool>,
) {
    if let Err(error) = run_ai(
        config,
        settings,
        frames,
        system,
        status.clone(),
        cleanup,
        snapshot_seq,
        stop,
    ) {
        let mut current = status.lock().unwrap_or_else(|error| error.into_inner());
        current.running = false;
        current.available = false;
        current.last_error = format!("{error:#}");
    }
}

fn run_ai(
    config: AiConfig,
    settings: Arc<HubSettingsStore>,
    frames: Arc<FrameHub>,
    system: Arc<SystemMonitor>,
    status: Arc<Mutex<AiStatus>>,
    cleanup: Arc<Mutex<()>>,
    snapshot_seq: Arc<std::sync::atomic::AtomicU64>,
    stop: Arc<AtomicBool>,
) -> Result<()> {
    if !config.runtime.is_file() {
        bail!("ONNX Runtime is missing: {}", config.runtime.display());
    }
    if !config.model.is_file() {
        bail!("AI model is missing: {}", config.model.display());
    }
    let _ = ort::init_from(&config.runtime).map_err(ort_error)?.commit();
    let builder = Session::builder().map_err(ort_error)?;
    let mut builder = builder.with_intra_threads(4).map_err(ort_error)?;
    let mut session = builder.commit_from_file(&config.model).map_err(ort_error)?;
    let inference_lock = InferenceLock::open()?;
    {
        let mut current = status.lock().unwrap_or_else(|error| error.into_inner());
        current.available = true;
        current.running = true;
        current.last_error.clear();
    }

    let mut snapshots = BTreeMap::<String, Instant>::new();
    let mut processed = BTreeMap::<String, u32>::new();
    let mut geometries = BTreeMap::<String, FrameGeometry>::new();
    let mut decoder = PersistentH264Decoder::default();
    let mut input_buf = vec![0f32; FRAME_BYTES];
    while !stop.load(Ordering::Acquire) {
        let started = Instant::now();
        let current_settings = settings.current();
        let host_temperature_c = system.battery().temperature_c;
        let (effective_interval_ms, thermal_throttled) =
            effective_ai_interval_ms(current_settings.ai_interval_ms, host_temperature_c);
        {
            let mut current = status.lock().unwrap_or_else(|error| error.into_inner());
            current.enabled = current_settings.ai_enabled;
            current.interval_ms = effective_interval_ms;
            current.threshold = current_settings.ai_threshold;
            current.min_person_area_ratio = current_settings.ai_min_person_area_ratio;
            current.snapshot_quality = current_settings.ai_snapshot_quality;
            current.thermal_throttled = thermal_throttled;
            current.host_temperature_c = host_temperature_c;
            current.persistent_decoder_restarts = decoder.restarts;
        }
        if !current_settings.ai_enabled {
            decoder.clear();
            sleep_interruptible(&stop, Duration::from_millis(250));
            continue;
        }
        let keyframes = frames.latest_keyframes();
        let active_devices: std::collections::BTreeSet<&str> =
            keyframes.iter().map(|(id, _)| id.as_str()).collect();
        decoder.retain_devices(&active_devices);
        for (device_id, keyframe) in keyframes {
            if stop.load(Ordering::Acquire) {
                break;
            }
            if processed.get(&device_id) == Some(&keyframe.sequence) {
                continue;
            }
            processed.insert(device_id.clone(), keyframe.sequence);
            let geom = if let Some((w, h)) = parse_sps_dimensions(&keyframe.data) {
                let detected = FrameGeometry::from_source(w, h, INPUT as u32);
                geometries.insert(device_id.clone(), detected);
                detected
            } else {
                geometries
                    .get(&device_id)
                    .copied()
                    .unwrap_or_else(FrameGeometry::default_vga)
            };
            let frame = match decoder.decode(&device_id, &keyframe.data, geom) {
                Ok(frame) => frame,
                Err(error) => {
                    update_error(&status, &device_id, error);
                    continue;
                }
            };
            let inference = Instant::now();
            let result = {
                let _guard = inference_lock.lock()?;
                infer_person(
                    &mut session,
                    &frame,
                    &mut input_buf,
                    geom,
                    current_settings.ai_threshold,
                    current_settings.ai_min_person_area_ratio,
                )
            };
            let result = match result {
                Ok(result) => result,
                Err(error) => {
                    update_error(&status, &device_id, error);
                    continue;
                }
            };
            let confidence = result.confidence;
            let inference_ms = inference.elapsed().as_secs_f64() * 1000.0;
            let mut snapshot = None;
            let mut snapshot_error = None;
            if !result.detections.is_empty()
                && snapshots.get(&device_id).is_none_or(|last| {
                    last.elapsed() >= Duration::from_secs(current_settings.ai_min_snapshot_seconds)
                })
            {
                match save_snapshot(
                    &config.data_dir,
                    &device_id,
                    &frame,
                    geom,
                    &result.detections,
                    current_settings.ai_snapshot_quality,
                ) {
                    Ok(path) => {
                        snapshots.insert(device_id.clone(), Instant::now());
                        snapshot_seq.fetch_add(1, Ordering::Release);
                        let snapshot_root = config.data_dir.join(&device_id).join("snapshot");
                        let _guard = cleanup.lock().unwrap_or_else(|error| error.into_inner());
                        if let Err(error) = clean_snapshot_root(
                            &snapshot_root,
                            current_settings.ai_snapshot_max_count,
                        ) {
                            warn!(device_id, error = %format!("{error:#}"), "AI snapshot cleanup failed");
                            snapshot_error = Some(format!("清理抓拍失败：{error:#}"));
                        }
                        snapshot = Some(path);
                    }
                    Err(error) => {
                        warn!(device_id, error = %format!("{error:#}"), "AI snapshot save failed");
                        snapshot_error = Some(format!("保存抓拍失败：{error:#}"));
                    }
                }
            }
            let mut current = status.lock().unwrap_or_else(|error| error.into_inner());
            current.inference_count = current.inference_count.saturating_add(1);
            current.last_person_count = result.detections.len();
            current.last_device_id.clone_from(&device_id);
            current.last_confidence = confidence;
            current.last_inference_ms = inference_ms;
            current.persistent_decoder_restarts = decoder.restarts;
            if snapshot.is_none() {
                if let Some(error) = &snapshot_error {
                    current.snapshot_failure_count =
                        current.snapshot_failure_count.saturating_add(1);
                    current.last_snapshot_error.clone_from(error);
                }
            }
            current.last_error = snapshot_error.unwrap_or_default();
            if let Some(path) = snapshot {
                current.detection_count = current.detection_count.saturating_add(1);
                current.last_snapshot = path.to_string_lossy().into_owned();
                current.last_snapshot_error.clear();
            }
        }
        sleep_interruptible(
            &stop,
            Duration::from_millis(effective_interval_ms).saturating_sub(started.elapsed()),
        );
    }
    Ok(())
}

struct PersistentDecoderProcess {
    geom: FrameGeometry,
    primed: bool,
    child: Child,
    stdin: ChildStdin,
    frames: Receiver<Result<Vec<u8>>>,
    _reader: JoinHandle<()>,
}

impl PersistentDecoderProcess {
    fn spawn(geom: FrameGeometry) -> Result<Self> {
        let filter = geom.pad_filter(INPUT as u32);
        let mut child = crate::platform::ffmpeg_command()
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-fflags",
                "+nobuffer",
                "-flags",
                "low_delay",
                "-threads",
                "1",
                "-probesize",
                "32",
                "-analyzeduration",
                "0",
                "-fpsprobesize",
                "0",
                "-f",
                "h264",
                "-i",
                "pipe:0",
                "-fps_mode",
                "passthrough",
                "-vf",
            ])
            .arg(filter)
            .args([
                "-pix_fmt",
                "bgr24",
                "-f",
                "rawvideo",
                "-flush_packets",
                "1",
                "pipe:1",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .context("start persistent FFmpeg AI decoder")?;
        let stdin = child.stdin.take().context("open persistent FFmpeg stdin")?;
        let mut stdout = child
            .stdout
            .take()
            .context("open persistent FFmpeg stdout")?;
        let (tx, rx) = mpsc::sync_channel::<Result<Vec<u8>>>(1);
        let reader = thread::Builder::new()
            .name("camera-hub-ai-dec-out".to_owned())
            .spawn(move || {
                loop {
                    let mut buf = vec![0u8; FRAME_BYTES];
                    match stdout.read_exact(&mut buf) {
                        Ok(()) => {
                            if tx.send(Ok(buf)).is_err() {
                                break;
                            }
                        }
                        Err(error) => {
                            let _ = tx.send(Err(anyhow::anyhow!(
                                "persistent FFmpeg stdout closed: {error}"
                            )));
                            break;
                        }
                    }
                }
            })?;
        Ok(Self {
            geom,
            primed: false,
            child,
            stdin,
            frames: rx,
            _reader: reader,
        })
    }

    fn decode_one(&mut self, access_unit: &[u8]) -> Result<Vec<u8>> {
        let max_writes = if self.primed { 1 } else { 3 };
        let mut frame = None;
        for attempt in 0..max_writes {
            self.stdin
                .write_all(access_unit)
                .context("write H264 keyframe to persistent FFmpeg")?;
            self.stdin
                .write_all(H264_AUD_NAL)
                .context("write AUD delimiter to persistent FFmpeg")?;
            self.stdin.flush().context("flush persistent FFmpeg stdin")?;
            if self.primed {
                break;
            }
            let wait = if attempt + 1 < max_writes {
                Duration::from_millis(80)
            } else {
                DECODER_READ_TIMEOUT
            };
            match self.frames.recv_timeout(wait) {
                Ok(result) => {
                    frame = Some(result?);
                    break;
                }
                Err(mpsc::RecvTimeoutError::Timeout) if attempt + 1 < max_writes => continue,
                Err(error) => {
                    return Err(anyhow::anyhow!(
                        "persistent FFmpeg decode timeout: {error}"
                    ));
                }
            }
        }
        self.primed = true;
        let mut frame = match frame {
            Some(first) => first,
            None => self
                .frames
                .recv_timeout(DECODER_READ_TIMEOUT)
                .map_err(|error| anyhow::anyhow!("persistent FFmpeg decode timeout: {error}"))??,
        };
        while let Ok(Ok(newer)) = self.frames.try_recv() {
            frame = newer;
        }
        Ok(frame)
    }
}

impl Drop for PersistentDecoderProcess {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[derive(Default)]
struct PersistentH264Decoder {
    processes: BTreeMap<String, PersistentDecoderProcess>,
    restarts: u64,
}

impl PersistentH264Decoder {
    fn clear(&mut self) {
        self.processes.clear();
    }

    fn retain_devices(&mut self, active: &std::collections::BTreeSet<&str>) {
        self.processes.retain(|id, _| active.contains(id.as_str()));
    }
    fn decode(&mut self, device_id: &str, access_unit: &[u8], geom: FrameGeometry) -> Result<Vec<u8>> {
        if self
            .processes
            .get(device_id)
            .is_some_and(|p| p.geom != geom)
        {
            self.processes.remove(device_id);
            self.restarts = self.restarts.saturating_add(1);
        }
        if !self.processes.contains_key(device_id) {
            match PersistentDecoderProcess::spawn(geom) {
                Ok(proc) => {
                    self.processes.insert(device_id.to_owned(), proc);
                }
                Err(error) => {
                    self.restarts = self.restarts.saturating_add(1);
                    warn!(device_id, error = %format!("{error:#}"), "persistent FFmpeg spawn failed; using oneshot");
                    return decode_h264_oneshot(access_unit, geom);
                }
            }
        }
        let result = self
            .processes
            .get_mut(device_id)
            .unwrap()
            .decode_one(access_unit);
        match result {
            Ok(frame) => Ok(frame),
            Err(error) => {
                warn!(device_id, error = %format!("{error:#}"), "persistent FFmpeg failed; falling back to oneshot");
                self.processes.remove(device_id);
                self.restarts = self.restarts.saturating_add(1);
                decode_h264_oneshot(access_unit, geom)
            }
        }
    }
}

fn decode_h264_oneshot(access_unit: &[u8], geom: FrameGeometry) -> Result<Vec<u8>> {
    let mut child = crate::platform::ffmpeg_command()
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "h264",
            "-i",
            "pipe:0",
        ])
        .args(["-frames:v", "1", "-vf"])
        .arg(geom.pad_filter(INPUT as u32))
        .args(["-pix_fmt", "bgr24", "-f", "rawvideo", "pipe:1"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("start FFmpeg AI decoder")?;
    let mut stdin = child.stdin.take().context("open FFmpeg AI stdin")?;
    let payload = access_unit.to_vec();
    let writer = thread::spawn(move || -> std::io::Result<()> {
        stdin.write_all(&payload)?;
        stdin.flush()
    });
    let output = child
        .wait_with_output()
        .context("wait for FFmpeg AI decoder")?;
    let _ = writer.join();
    if !output.status.success() {
        bail!(
            "FFmpeg AI decode failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    if output.stdout.len() != FRAME_BYTES {
        bail!(
            "FFmpeg AI frame has {} bytes, expected {FRAME_BYTES}",
            output.stdout.len()
        );
    }
    Ok(output.stdout)
}

fn infer_person(
    session: &mut Session,
    frame: &[u8],
    input: &mut [f32],
    geom: FrameGeometry,
    threshold: f32,
    min_person_area_ratio: f32,
) -> Result<PersonInference> {
    let plane = INPUT * INPUT;
    for (index, pixel) in frame.chunks_exact(3).enumerate() {
        input[index] = f32::from(pixel[0]);
        input[plane + index] = f32::from(pixel[1]);
        input[plane * 2 + index] = f32::from(pixel[2]);
    }
    let tensor = TensorRef::from_array_view(([1usize, 3, INPUT, INPUT], &*input))
        .map_err(ort_error)?;
    let outputs = session.run(ort::inputs![tensor]).map_err(ort_error)?;
    let (_, values) = outputs[0].try_extract_tensor::<f32>().map_err(ort_error)?;
    decode_people(values, geom, threshold, min_person_area_ratio)
}

fn decode_people(
    values: &[f32],
    geom: FrameGeometry,
    threshold: f32,
    min_person_area_ratio: f32,
) -> Result<PersonInference> {
    const ATTRIBUTES: usize = 85;
    if values.len() % ATTRIBUTES != 0 {
        bail!("unexpected YOLOX output length {}", values.len());
    }
    let source_w = geom.source_width as f32;
    let source_h = geom.source_height as f32;
    let content_w = geom.scaled_width as f32;
    let content_h = geom.scaled_height as f32;
    let scale_x = source_w / content_w;
    let scale_y = source_h / content_h;
    let mut confidence = 0.0f32;
    let prediction_count = values.len() / ATTRIBUTES;
    let expected_count = YOLOX_STRIDES
        .iter()
        .map(|stride| (INPUT / stride).pow(2))
        .sum::<usize>();
    if prediction_count != expected_count {
        bail!("unexpected YOLOX prediction count {prediction_count}, expected {expected_count}");
    }
    let mut detections = values
        .chunks_exact(ATTRIBUTES)
        .enumerate()
        .filter_map(|(index, prediction)| {
            let score = prediction[4] * prediction[5];
            confidence = confidence.max(score);
            if score < threshold {
                return None;
            }
            let (center_x, center_y, width, height) = decode_yolox_box(index, prediction)?;
            let left = (center_x - width * 0.5).clamp(0.0, content_w);
            let top = (center_y - height * 0.5).clamp(0.0, content_h);
            let right = (center_x + width * 0.5).clamp(0.0, content_w);
            let bottom = (center_y + height * 0.5).clamp(0.0, content_h);
            let detection = Detection {
                x: left * scale_x,
                y: top * scale_y,
                width: (right - left) * scale_x,
                height: (bottom - top) * scale_y,
                confidence: score,
            };
            (right > left + 1.0
                && bottom > top + 1.0
                && person_area_ratio(&detection, geom) >= min_person_area_ratio)
                .then_some(detection)
        })
        .collect::<Vec<_>>();
    detections.sort_by(|left, right| right.confidence.total_cmp(&left.confidence));
    let mut selected = Vec::<Detection>::new();
    for detection in detections {
        if selected
            .iter()
            .all(|existing| intersection_over_union(&detection, existing) < NMS_IOU_THRESHOLD)
        {
            selected.push(detection);
            if selected.len() == MAX_DETECTIONS {
                break;
            }
        }
    }
    Ok(PersonInference {
        confidence,
        detections: selected,
    })
}

fn person_area_ratio(detection: &Detection, geom: FrameGeometry) -> f32 {
    detection.width * detection.height / (geom.source_width as f32 * geom.source_height as f32)
}

fn decode_yolox_box(index: usize, prediction: &[f32]) -> Option<(f32, f32, f32, f32)> {
    let mut offset = 0usize;
    for stride in YOLOX_STRIDES {
        let grid_size = INPUT / stride;
        let cells = grid_size * grid_size;
        if index < offset + cells {
            let cell = index - offset;
            let grid_x = cell % grid_size;
            let grid_y = cell / grid_size;
            let stride = stride as f32;
            return Some((
                (prediction[0] + grid_x as f32) * stride,
                (prediction[1] + grid_y as f32) * stride,
                prediction[2].exp() * stride,
                prediction[3].exp() * stride,
            ));
        }
        offset += cells;
    }
    None
}

fn intersection_over_union(left: &Detection, right: &Detection) -> f32 {
    let x1 = left.x.max(right.x);
    let y1 = left.y.max(right.y);
    let x2 = (left.x + left.width).min(right.x + right.width);
    let y2 = (left.y + left.height).min(right.y + right.height);
    let intersection = (x2 - x1).max(0.0) * (y2 - y1).max(0.0);
    let union = left.width * left.height + right.width * right.height - intersection;
    if union <= 0.0 {
        0.0
    } else {
        intersection / union
    }
}

fn extract_active_bgr(frame: &[u8], geom: FrameGeometry) -> Result<Vec<u8>> {
    let sw = geom.scaled_width as usize;
    let sh = geom.scaled_height as usize;
    let expected = INPUT * sh * 3;
    let src = frame
        .get(..expected)
        .context("AI snapshot frame is shorter than its image content")?;
    if sw == INPUT {
        return Ok(src.to_vec());
    }
    let row_bytes = sw * 3;
    let stride = INPUT * 3;
    let mut out = Vec::with_capacity(row_bytes * sh);
    for row in 0..sh {
        let start = row * stride;
        out.extend_from_slice(&src[start..start + row_bytes]);
    }
    Ok(out)
}

fn save_snapshot(
    data_dir: &Path,
    device_id: &str,
    frame: &[u8],
    geom: FrameGeometry,
    detections: &[Detection],
    quality: u8,
) -> Result<PathBuf> {
    // The model's padding is not part of the photograph. Trim raw pixels before
    // encoding so the APK does not need FFmpeg's crop filter.
    let pixels = extract_active_bgr(frame, geom)?;
    let video_size = format!("{}x{}", geom.scaled_width, geom.scaled_height);
    let china = Utc::now() + ChronoDuration::hours(8);
    let directory = data_dir
        .join(device_id)
        .join("snapshot")
        .join(china.format("%Y%m%d").to_string());
    std::fs::create_dir_all(&directory)?;
    let name = format!(
        "{}_{:03}.jpg",
        china.format("%Y%m%d_%H%M%S"),
        china.nanosecond() / 1_000_000
    );
    let path = directory.join(name);
    let filter = snapshot_filter(geom, detections);
    let mut child = crate::platform::ffmpeg_command()
        .args([
            "-nostdin",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "rawvideo",
            "-pixel_format",
            "bgr24",
            "-video_size",
        ])
        .arg(video_size)
        .args(["-i", "pipe:0", "-frames:v", "1", "-vf"])
        .arg(filter)
        .arg("-q:v")
        .arg(jpeg_qscale(quality).to_string())
        .arg("-y")
        .arg(&path)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .context("spawn FFmpeg AI snapshot")?;
    child
        .stdin
        .take()
        .context("FFmpeg AI snapshot stdin missing")?
        .write_all(&pixels)?;
    let output = child
        .wait_with_output()
        .context("wait for FFmpeg AI snapshot")?;
    if !output.status.success() {
        bail!(
            "FFmpeg AI snapshot failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(path)
}

#[derive(Debug)]
struct SnapshotFile {
    path: PathBuf,
    modified: SystemTime,
    size: u64,
}

fn clean_all_snapshots(data_dir: &Path, max_count: u64) -> Result<SnapshotCleanup> {
    let mut total = SnapshotCleanup::default();
    let devices = match fs::read_dir(data_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(total),
        Err(error) => return Err(error.into()),
    };
    for device in devices.flatten().filter(|entry| entry.path().is_dir()) {
        let cleanup = clean_snapshot_root(&device.path().join("snapshot"), max_count)?;
        total.removed_files = total.removed_files.saturating_add(cleanup.removed_files);
        total.removed_bytes = total.removed_bytes.saturating_add(cleanup.removed_bytes);
        total.remaining_files = total
            .remaining_files
            .saturating_add(cleanup.remaining_files);
    }
    Ok(total)
}

fn clean_snapshot_root(root: &Path, max_count: u64) -> Result<SnapshotCleanup> {
    let days = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(SnapshotCleanup::default());
        }
        Err(error) => return Err(error.into()),
    };
    let mut files = Vec::<SnapshotFile>::new();
    for day in days.flatten().filter(|entry| entry.path().is_dir()) {
        for entry in fs::read_dir(day.path())?.flatten() {
            let path = entry.path();
            let name = entry.file_name();
            if !path.is_file() || !managed_snapshot_name(&name.to_string_lossy()) {
                continue;
            }
            let metadata = entry.metadata()?;
            let Ok(modified) = metadata.modified() else {
                continue;
            };
            files.push(SnapshotFile {
                path,
                modified,
                size: metadata.len(),
            });
        }
    }
    files.sort_by(|left, right| {
        left.modified
            .cmp(&right.modified)
            .then_with(|| left.path.cmp(&right.path))
    });

    let mut cleanup = SnapshotCleanup::default();
    let max_count = usize::try_from(max_count).unwrap_or(usize::MAX);
    let remove_count = files.len().saturating_sub(max_count);
    for file in files.iter().take(remove_count) {
        remove_snapshot_file(file, &mut cleanup)?;
    }
    cleanup.remaining_files = u64::try_from(files.len() - remove_count).unwrap_or(u64::MAX);
    remove_empty_snapshot_days(root);
    Ok(cleanup)
}

fn remove_snapshot_file(file: &SnapshotFile, cleanup: &mut SnapshotCleanup) -> Result<()> {
    match fs::remove_file(&file.path) {
        Ok(()) => {
            cleanup.removed_files = cleanup.removed_files.saturating_add(1);
            cleanup.removed_bytes = cleanup.removed_bytes.saturating_add(file.size);
            Ok(())
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

fn remove_empty_snapshot_days(root: &Path) {
    let Ok(days) = fs::read_dir(root) else {
        return;
    };
    for day in days.flatten().filter(|entry| entry.path().is_dir()) {
        let _ = fs::remove_dir(day.path());
    }
}

fn managed_snapshot_name(name: &str) -> bool {
    name.ends_with(".jpg")
        && name
            .get(..8)
            .is_some_and(|date| date.bytes().all(|byte| byte.is_ascii_digit()))
}

fn jpeg_qscale(quality: u8) -> u8 {
    let quality = u16::from(quality.clamp(1, 100));
    let distance = 100 - quality;
    u8::try_from(2 + (distance * 29 + 49) / 99).unwrap_or(31)
}

fn snapshot_filter(geom: FrameGeometry, detections: &[Detection]) -> String {
    let source_w = geom.source_width as f32;
    let source_h = geom.source_height as f32;
    let mut filters = vec![format!("scale={}:{}", geom.source_width, geom.source_height)];
    for detection in detections {
        let x = detection.x.round().clamp(0.0, source_w - 1.0) as i32;
        let y = detection.y.round().clamp(0.0, source_h - 1.0) as i32;
        let width = detection.width.round().clamp(1.0, source_w - x as f32) as i32;
        let height = detection.height.round().clamp(1.0, source_h - y as f32) as i32;
        filters.push(format!(
            "drawbox=x={x}:y={y}:w={width}:h={height}:color=0x36e6a5:t=3"
        ));
        // The APK's FFmpeg has drawbox, but no drawtext/font dependencies.
        #[cfg(not(feature = "android-app"))]
        filters.push(format!(
            "drawtext=x={x}:y=max(0\\,{y}-22):text='person {:.2}':\
             expansion=none:fontsize=18:fontcolor=white:box=1:boxcolor=black@0.65",
            detection.confidence
        ));
    }
    filters.join(",")
}

fn update_error(status: &Mutex<AiStatus>, device_id: &str, error: anyhow::Error) {
    let mut current = status.lock().unwrap_or_else(|error| error.into_inner());
    current.last_device_id = device_id.to_owned();
    current.last_error = format!("{error:#}");
}

fn ort_error(error: impl std::fmt::Display) -> anyhow::Error {
    anyhow::anyhow!(error.to_string())
}

fn sleep_interruptible(stop: &AtomicBool, duration: Duration) {
    let mut remaining = duration;
    while !stop.load(Ordering::Acquire) && !remaining.is_zero() {
        let slice = remaining.min(Duration::from_millis(100));
        thread::sleep(slice);
        remaining = remaining.saturating_sub(slice);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_person_box_and_confidence() {
        let mut values = vec![0.0f32; 85 * 3549];
        let index = 10 * 52 + 20;
        let prediction = &mut values[index * 85..(index + 1) * 85];
        prediction[0] = 0.5;
        prediction[1] = 0.5;
        prediction[2] = 80.0f32.ln() - 8.0f32.ln();
        prediction[3] = 160.0f32.ln() - 8.0f32.ln();
        prediction[4] = 0.9;
        prediction[5] = 0.7;
        let result = decode_people(&values, FrameGeometry::default_vga(), 0.3, 0.02).unwrap();
        assert!((result.confidence - 0.63).abs() < 0.0001);
        assert_eq!(result.detections.len(), 1);
        let detection = &result.detections[0];
        assert!((detection.x - 190.769).abs() < 0.01);
        assert!((detection.y - 6.153).abs() < 0.01);
        assert!((detection.width - 123.076).abs() < 0.01);
        assert!((detection.height - 246.153).abs() < 0.01);
    }

    #[test]
    fn suppresses_overlapping_person_boxes() {
        let mut values = vec![0.0f32; 85 * 3549];
        for index in [10 * 52 + 20, 10 * 52 + 21] {
            let prediction = &mut values[index * 85..(index + 1) * 85];
            prediction[0] = if index % 52 == 20 { 0.5 } else { -0.5 };
            prediction[1] = 0.5;
            prediction[2] = 100.0f32.ln() - 8.0f32.ln();
            prediction[3] = 140.0f32.ln() - 8.0f32.ln();
            prediction[4] = 0.9;
            prediction[5] = 0.8;
        }
        values[(10 * 52 + 21) * 85 + 4] = 0.8;
        let result = decode_people(&values, FrameGeometry::default_vga(), 0.3, 0.02).unwrap();
        assert_eq!(result.detections.len(), 1);
    }

    #[test]
    fn rejects_person_boxes_below_minimum_frame_area() {
        let mut values = vec![0.0f32; 85 * 3549];
        let index = 10 * 52 + 20;
        let prediction = &mut values[index * 85..(index + 1) * 85];
        prediction[0] = 0.5;
        prediction[1] = 0.5;
        prediction[2] = 32.0f32.ln() - 8.0f32.ln();
        prediction[3] = 64.0f32.ln() - 8.0f32.ln();
        prediction[4] = 0.9;
        prediction[5] = 0.7;

        let result = decode_people(&values, FrameGeometry::default_vga(), 0.3, 0.02).unwrap();

        assert!(result.detections.is_empty());
    }

    #[test]
    fn keeps_person_box_at_minimum_frame_area() {
        let geom = FrameGeometry::default_vga();
        let detection = Detection {
            x: 10.0,
            y: 20.0,
            width: geom.source_width as f32 * 0.1,
            height: geom.source_height as f32 * 0.2,
            confidence: 0.81,
        };

        assert!((person_area_ratio(&detection, geom) - 0.02).abs() < f32::EPSILON);
        assert!(person_area_ratio(&detection, geom) >= 0.02);
    }

    #[test]
    fn builds_snapshot_box_and_label_filter() {
        let filter = snapshot_filter(
            FrameGeometry::default_vga(),
            &[Detection {
                x: 10.0,
                y: 20.0,
                width: 100.0,
                height: 200.0,
                confidence: 0.81,
            }],
        );
        assert!(filter.starts_with("scale=640:480"));
        assert!(filter.contains("drawbox=x=10:y=20:w=100:h=200"));
        #[cfg(not(feature = "android-app"))]
        assert!(filter.contains("text='person 0.81'"));
        #[cfg(feature = "android-app")]
        assert!(!filter.contains("drawtext"));
    }

    #[test]
    fn maps_hd_and_portrait_geometry_and_extracts_active_bgr() {
        let hd = FrameGeometry::from_source(1280, 720, INPUT as u32);
        let mut values = vec![0.0f32; 85 * 3549];
        let index = 10 * 52 + 20;
        let prediction = &mut values[index * 85..(index + 1) * 85];
        prediction[0] = 0.5;
        prediction[1] = 0.5;
        prediction[2] = 100.0f32.ln() - 8.0f32.ln();
        prediction[3] = 120.0f32.ln() - 8.0f32.ln();
        prediction[4] = 0.9;
        prediction[5] = 0.9;
        let res = decode_people(&values, hd, 0.3, 0.01).unwrap();
        assert_eq!(res.detections.len(), 1);
        assert!(res.detections[0].x + res.detections[0].width <= 1280.0);
        assert!(res.detections[0].y + res.detections[0].height <= 720.0);
        assert!(snapshot_filter(hd, &res.detections).starts_with("scale=1280:720"));

        let portrait = FrameGeometry::from_source(720, 1280, INPUT as u32);
        let mut frame = vec![0x72u8; FRAME_BYTES];
        for row in 0..portrait.scaled_height as usize {
            for col in 0..portrait.scaled_width as usize {
                let off = (row * INPUT + col) * 3;
                frame[off] = 1;
                frame[off + 1] = 2;
                frame[off + 2] = 3;
            }
        }
        let trimmed = extract_active_bgr(&frame, portrait).unwrap();
        assert_eq!(
            trimmed.len(),
            (portrait.scaled_width * portrait.scaled_height * 3) as usize
        );
        assert!(trimmed.chunks_exact(3).all(|p| p == [1, 2, 3]));
    }

    #[test]
    fn thermal_throttling_scales_ai_interval() {
        assert_eq!(effective_ai_interval_ms(1000, None), (1000, false));
        assert_eq!(effective_ai_interval_ms(1000, Some(39.0)), (1000, false));
        assert_eq!(effective_ai_interval_ms(1000, Some(42.5)), (5000, true));
        assert_eq!(effective_ai_interval_ms(1000, Some(46.0)), (10_000, true));
        assert_eq!(effective_ai_interval_ms(4000, Some(47.0)), (16_000, true));
    }

    #[test]
    fn limits_snapshot_count_without_removing_unknown_files() {
        let root = temporary_snapshot_root("count");
        let day = root.join("20260814");
        fs::create_dir_all(&day).unwrap();
        for name in [
            "20260814_100000_000.jpg",
            "20260814_100001_000.jpg",
            "20260814_100002_000.jpg",
        ] {
            fs::write(day.join(name), name.as_bytes()).unwrap();
            thread::sleep(Duration::from_millis(2));
        }
        fs::write(day.join("notes.txt"), b"keep").unwrap();

        let cleanup = clean_snapshot_root(&root, 2).unwrap();

        assert_eq!(cleanup.removed_files, 1);
        assert_eq!(cleanup.remaining_files, 2);
        assert!(day.join("notes.txt").is_file());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn maps_snapshot_quality_to_ffmpeg_jpeg_qscale() {
        assert_eq!(jpeg_qscale(100), 2);
        assert_eq!(jpeg_qscale(95), 3);
        assert_eq!(jpeg_qscale(1), 31);
    }

    fn temporary_snapshot_root(label: &str) -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!(
            "camera-hub-ai-snapshot-{label}-{}-{nonce}",
            std::process::id()
        ))
    }
}
