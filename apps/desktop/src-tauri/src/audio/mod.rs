//! Capture: mic -> lock-free ring buffer -> WAL file -> VAD gate. Emits
//! AudioPersisted (non-negotiable #2).
//!
//! `wal` is real (P1, PRD P0-4): write-ahead persistence + crash recovery.
//! cpal capture now feeds a lock-free ring buffer; the drain thread owns WAL
//! writes and resamples native device rates back to the 16 kHz WAL contract.
//! The VAD gate contract is in `vad`; the production Silero adapter lands with
//! ASR.
#![allow(dead_code)]

pub(crate) mod inputs;
pub mod vad;
pub mod wal;

use crate::events::{SessionEvent, SessionId};
use audioadapter_buffers::direct::InterleavedSlice;
use cpal::traits::{DeviceTrait, StreamTrait};
use ringbuf::{
    traits::{Consumer, Producer, Split},
    HeapCons, HeapProd, HeapRb,
};
use rubato::{Fft, FixedSync, Indexing, Resampler};
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    Arc,
};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use ulid::Ulid;

const INPUT_RING_SECONDS: usize = 2;
const DRAIN_CHUNK_SAMPLES: usize = 1024;
const DRAIN_IDLE_SLEEP: Duration = Duration::from_millis(5);
const MIC_STALL_MS: u64 = 1_500;
const FALLBACK_INPUT_SAMPLE_RATES: [cpal::SampleRate; 3] = [48_000, 44_100, 32_000];

/// Metadata for a capture whose WAL was finalized and is ready for downstream
/// recognition/history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureSessionSummary {
    pub id: SessionId,
    pub wal_path: PathBuf,
    pub samples_written: u64,
    pub dropped_input_samples: u64,
    pub started_ms: u64,
    pub finalized_ms: u64,
}

impl CaptureSessionSummary {
    pub fn audio_persisted_event(&self) -> SessionEvent {
        SessionEvent::AudioPersisted {
            id: self.id,
            wal_path: self.wal_path.display().to_string(),
        }
    }
}

/// Metadata for a short/accidental capture that was discarded before ASR.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscardedCapture {
    pub id: SessionId,
    pub wal_path: PathBuf,
    pub started_ms: u64,
    pub discarded_ms: u64,
    pub dropped_input_samples: u64,
    pub removed: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum CaptureRuntimeError {
    #[error("capture session already active: {0:?}")]
    AlreadyActive(SessionId),
    #[error("no active capture session")]
    NoActiveSession,
    #[error("wal: {0}")]
    Wal(#[from] wal::WalError),
    #[error("capture file io: {0}")]
    Io(#[from] std::io::Error),
    #[error("no default input device")]
    NoInputDevice,
    #[error("Selected input unavailable. Reconnect it or choose another microphone.")]
    SelectedInputUnavailable,
    #[error("no supported input config can feed {0} Hz WAL PCM")]
    NoSupportedInputConfig(u32),
    #[error("unsupported input sample format: {0}")]
    UnsupportedSampleFormat(cpal::SampleFormat),
    #[error("input config: {0}")]
    InputConfig(#[from] cpal::SupportedStreamConfigsError),
    #[error("build input stream: {0}")]
    BuildInputStream(#[from] cpal::BuildStreamError),
    #[error("play input stream: {0}")]
    PlayInputStream(#[from] cpal::PlayStreamError),
    #[error("resampler construction: {0}")]
    ResamplerConstruction(#[from] rubato::ResamplerConstructionError),
    #[error("input drain: {0}")]
    Drain(#[from] DrainError),
    #[error("input drain thread panicked")]
    DrainThreadPanicked,
}

#[derive(Debug, thiserror::Error)]
pub enum DrainError {
    #[error("wal: {0}")]
    Wal(#[from] wal::WalError),
    #[error("resample: {0}")]
    Resample(#[from] rubato::ResampleError),
    #[error("audio adapter: {0}")]
    Adapter(#[from] audioadapter_buffers::SizeError),
}

/// Local-only input health. No PCM or transcript crosses this boundary.
#[derive(Clone, Debug, serde::Serialize)]
pub struct MicStatus {
    pub paused: bool,
    pub device: String,
    pub received: bool,
    pub speech: bool,
    pub elapsed_ms: u64,
    pub stalled: bool,
    pub fault: bool,
    pub dropped_input_samples: u64,
}

/// One-way gate for a single recording. The deadline worker needs neither
/// the recorder lock nor the decoder to close the producer. A stale timer
/// cannot affect the next capture, including on the same physical device.
#[derive(Clone)]
pub(crate) struct InputCutoff {
    started: Instant,
    end_ms: Arc<AtomicU64>,
}

impl Default for InputCutoff {
    fn default() -> Self {
        Self {
            started: Instant::now(),
            end_ms: Arc::new(AtomicU64::new(u64::MAX)),
        }
    }
}

impl InputCutoff {
    pub(crate) fn close(&self) {
        let elapsed = self.started.elapsed().as_millis() as u64;
        self.end_ms.fetch_min(elapsed, Ordering::AcqRel);
    }

    pub(crate) fn closed(&self) -> bool {
        self.end_ms.load(Ordering::Acquire) != u64::MAX
    }
}

struct MicMonitor {
    cutoff: InputCutoff,
    device: String,
    // Even epochs listen, odd epochs mute. A complete pause/resume between
    // callbacks must still force a new timestamp boundary on the next packet.
    epoch: AtomicU64,
    received_epoch: AtomicU64,
    speech_epoch: AtomicU64,
    last_packet_ms: AtomicU64,
    fault: AtomicBool,
    dropped: AtomicU64,
}

impl MicMonitor {
    fn new(device: String) -> Self {
        Self {
            device,
            cutoff: InputCutoff::default(),
            epoch: AtomicU64::new(0),
            received_epoch: AtomicU64::new(u64::MAX),
            speech_epoch: AtomicU64::new(u64::MAX),
            last_packet_ms: AtomicU64::new(0),
            fault: AtomicBool::new(false),
            dropped: AtomicU64::new(0),
        }
    }

    fn elapsed_ms(&self) -> u64 {
        self.cutoff.started.elapsed().as_millis() as u64
    }

    fn observe_stall(&self, now: u64) -> bool {
        // A slow focus query after the tail cannot create a false stall.
        // A real interruption just before closure must still block delivery.
        let now = now.min(self.cutoff.end_ms.load(Ordering::Acquire));
        let stalled = self.epoch.load(Ordering::Acquire) & 1 == 0
            && now.saturating_sub(self.last_packet_ms.load(Ordering::Acquire)) >= MIC_STALL_MS;
        if stalled {
            self.fault.store(true, Ordering::Release);
        }
        stalled
    }

    fn status(&self) -> MicStatus {
        let elapsed_ms = self.elapsed_ms();
        let epoch = self.epoch.load(Ordering::Acquire);
        let paused = epoch & 1 == 1;
        let stalled = self.observe_stall(elapsed_ms);
        let dropped_input_samples = self.dropped.load(Ordering::Acquire);
        let fault = self.fault.load(Ordering::Acquire) || dropped_input_samples != 0;
        let received = !paused && self.received_epoch.load(Ordering::Acquire) == epoch;
        MicStatus {
            paused,
            device: self.device.clone(),
            received,
            speech: received && !fault && self.speech_epoch.load(Ordering::Acquire) == epoch,
            elapsed_ms,
            stalled,
            fault,
            dropped_input_samples,
        }
    }

    fn set_paused(&self, paused: bool) {
        let epoch = self.epoch.load(Ordering::Acquire);
        if (epoch & 1 == 1) != paused {
            let now = self.elapsed_ms();
            self.observe_stall(now);
            self.last_packet_ms.store(now, Ordering::Release);
            self.epoch.store(epoch.wrapping_add(1), Ordering::Release);
        }
    }
}

/// Real-time callback state. Use the same stream's capture clock to exclude
/// packets spanning a resume boundary, even after a driver queue backs up.
#[derive(Default)]
struct PacketGate {
    epoch: u64,
    resume_after: Option<cpal::StreamInstant>,
}

impl PacketGate {
    fn push<T: CaptureSample + Copy>(
        &mut self,
        data: &[T],
        channels: usize,
        timestamp: cpal::InputStreamTimestamp,
        monitor: &MicMonitor,
        producer: &mut HeapProd<f32>,
    ) {
        let epoch = monitor.epoch.load(Ordering::Acquire);
        if !data.is_empty() && !monitor.cutoff.closed() && self.allows(epoch, timestamp) {
            monitor.received_epoch.store(epoch, Ordering::Release);
            push_interleaved_mono(data, channels, producer, &monitor.dropped);
        }
    }

    fn allows(&mut self, epoch: u64, timestamp: cpal::InputStreamTimestamp) -> bool {
        if epoch & 1 == 1 {
            return false;
        }
        if self.epoch != epoch {
            self.epoch = epoch;
            self.resume_after = Some(timestamp.callback);
            return false;
        }
        !self
            .resume_after
            .is_some_and(|cutoff| timestamp.capture <= cutoff)
    }
}

/// Owned by the drain thread. Only inspect audio after a successful WAL
/// append. Keep at most 384 ms of normalized PCM, updated every 128 ms.
struct MicMeter {
    monitor: Arc<MicMonitor>,
    epoch: u64,
    window: Vec<f32>,
}

impl MicMeter {
    fn new(monitor: Arc<MicMonitor>) -> Self {
        Self {
            monitor,
            epoch: 0,
            window: Vec::with_capacity(6_144),
        }
    }

    fn append(&mut self, samples: &[f32]) {
        let epoch = self.monitor.epoch.load(Ordering::Acquire);
        if self.epoch != epoch {
            self.epoch = epoch;
            self.window.clear();
        }
        if epoch & 1 == 1 || self.monitor.received_epoch.load(Ordering::Acquire) != epoch {
            return;
        }
        let now = self.monitor.elapsed_ms();
        self.monitor.observe_stall(now);
        self.monitor.last_packet_ms.store(now, Ordering::Release);
        for &sample in samples {
            self.window.push(sample);
            if matches!(self.window.len(), 2_048 | 4_096 | 6_144) {
                let speech = vad::speech_presence(&self.window) == vad::SpeechPresence::Speech;
                self.monitor
                    .speech_epoch
                    .store(if speech { epoch } else { u64::MAX }, Ordering::Release);
                if self.window.len() == 6_144 {
                    self.window.drain(..2_048);
                }
            }
        }
    }
}

struct ActiveWalSession {
    id: SessionId,
    input: ActiveCaptureInput,
    started_ms: u64,
}

enum ActiveCaptureInput {
    WalOnly(wal::WalWriter),
    Mic(MicCaptureSession),
}

impl ActiveCaptureInput {
    fn stop(self) -> Result<StoppedCaptureInput, CaptureRuntimeError> {
        match self {
            Self::WalOnly(writer) => Ok(StoppedCaptureInput {
                mic_fault: false,
                writer,
                dropped_input_samples: 0,
            }),
            Self::Mic(session) => session.stop_and_reclaim(),
        }
    }
}

struct StoppedCaptureInput {
    mic_fault: bool,
    writer: wal::WalWriter,
    dropped_input_samples: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CaptureInputMode {
    DefaultMic,
    WalOnly,
}

struct MicCaptureSession {
    stream: Option<cpal::Stream>,
    stop: Arc<AtomicBool>,
    monitor: Arc<MicMonitor>,
    drain_thread: Option<JoinHandle<Result<wal::WalWriter, DrainError>>>,
}

impl MicCaptureSession {
    fn start(
        prepared: PreparedMicInput,
        writer: wal::WalWriter,
    ) -> Result<Self, CaptureRuntimeError> {
        let stop = Arc::new(AtomicBool::new(false));
        let monitor = prepared.monitor;
        let drain = WalDrain::new(prepared.source_sample_rate)?;
        let drain_thread = spawn_drain_thread(
            prepared.consumer,
            writer,
            Arc::clone(&stop),
            drain,
            Arc::clone(&monitor),
        );
        let session = Self {
            stream: Some(prepared.stream),
            stop,
            monitor,
            drain_thread: Some(drain_thread),
        };

        let Some(stream) = session.stream.as_ref() else {
            return Err(CaptureRuntimeError::DrainThreadPanicked);
        };
        // Device setup or a permission dialog may have taken seconds.
        session
            .monitor
            .last_packet_ms
            .store(session.monitor.elapsed_ms(), Ordering::Release);
        if let Err(err) = stream.play() {
            if let Ok(stopped) = session.stop_and_reclaim() {
                let path = stopped.writer.path().to_path_buf();
                drop(stopped.writer);
                let _ = wal::zeroize_and_remove_wal(&path);
            }
            return Err(CaptureRuntimeError::PlayInputStream(err));
        }

        Ok(session)
    }

    fn stop_and_reclaim(mut self) -> Result<StoppedCaptureInput, CaptureRuntimeError> {
        self.monitor.observe_stall(self.monitor.elapsed_ms());
        drop(self.stream.take());
        self.stop.store(true, Ordering::Release);
        let writer = self
            .drain_thread
            .take()
            .ok_or(CaptureRuntimeError::DrainThreadPanicked)?
            .join()
            .map_err(|_| CaptureRuntimeError::DrainThreadPanicked)??;
        Ok(StoppedCaptureInput {
            mic_fault: self.monitor.fault.load(Ordering::Acquire) || writer.samples_written() == 0,
            writer,
            dropped_input_samples: self.monitor.dropped.load(Ordering::Acquire),
        })
    }
}

struct PreparedMicInput {
    stream: cpal::Stream,
    consumer: HeapCons<f32>,
    monitor: Arc<MicMonitor>,
    source_sample_rate: cpal::SampleRate,
}

impl PreparedMicInput {
    fn new(selected: Option<&inputs::Endpoint>) -> Result<Self, CaptureRuntimeError> {
        let device = inputs::resolve(selected)?;
        let supported = choose_input_config(&device)?;
        let sample_format = supported.sample_format();
        let config = supported.config();
        let channels = usize::from(config.channels);
        let source_sample_rate = config.sample_rate;
        let rb = HeapRb::<f32>::new((source_sample_rate as usize) * INPUT_RING_SECONDS);
        let (producer, consumer) = rb.split();
        let device_name = inputs::status_label(&device, selected);
        let monitor = Arc::new(MicMonitor::new(device_name));
        let stream = build_input_stream(
            &device,
            &config,
            sample_format,
            producer,
            Arc::clone(&monitor),
            channels,
        )?;

        Ok(Self {
            stream,
            consumer,
            monitor,
            source_sample_rate,
        })
    }
}

/// Minimal runtime owner for P1 hotkey capture: one active dictation maps to one
/// app-data `sessions/{ulid}.wav` WAL. Production mode starts a cpal input stream
/// whose realtime callback only downmixes into a lock-free ring; the drain thread
/// owns WAL writes.
pub struct WalCaptureRuntime {
    sessions_dir: PathBuf,
    active: Option<ActiveWalSession>,
    input_mode: CaptureInputMode,
    selected_input: Option<inputs::Endpoint>,
    last_mic_fault: bool,
}

impl WalCaptureRuntime {
    pub fn new(app_data_dir: impl Into<PathBuf>) -> Self {
        Self::with_input_mode(app_data_dir, CaptureInputMode::DefaultMic)
    }

    pub fn new_wal_only(app_data_dir: impl Into<PathBuf>) -> Self {
        Self::with_input_mode(app_data_dir, CaptureInputMode::WalOnly)
    }

    fn with_input_mode(app_data_dir: impl Into<PathBuf>, input_mode: CaptureInputMode) -> Self {
        Self {
            sessions_dir: app_data_dir.into().join("sessions"),
            active: None,
            input_mode,
            selected_input: None,
            last_mic_fault: false,
        }
    }

    pub fn sessions_dir(&self) -> &Path {
        &self.sessions_dir
    }

    pub fn active_session_id(&self) -> Option<SessionId> {
        self.active.as_ref().map(|session| session.id)
    }

    fn monitor(&self) -> Option<&MicMonitor> {
        match &self.active.as_ref()?.input {
            ActiveCaptureInput::Mic(mic) => Some(&mic.monitor),
            ActiveCaptureInput::WalOnly(_) => None,
        }
    }

    pub(crate) fn input_cutoff(&self) -> Option<InputCutoff> {
        self.monitor().map(|mic| mic.cutoff.clone())
    }

    pub(crate) fn close_input(&self) {
        if let Some(monitor) = self.monitor() {
            monitor.cutoff.close();
        }
    }

    pub fn set_capture_paused(&mut self, paused: bool) -> Result<(), String> {
        let monitor = self
            .monitor()
            .ok_or_else(|| "No active microphone.".to_owned())?;
        monitor.set_paused(paused);
        Ok(())
    }

    pub fn mic_status(&self) -> Option<MicStatus> {
        self.monitor().map(MicMonitor::status)
    }

    pub fn active_mic_fault(&self) -> bool {
        self.mic_status().is_some_and(|status| status.fault)
    }

    /// Includes stream errors that arrived after the last UI poll but before
    /// CPAL shut down. Check immediately after a successful finalize_capture.
    pub fn last_mic_fault(&self) -> bool {
        self.last_mic_fault
    }

    pub fn start_capture(&mut self, at_ms: u64) -> Result<SessionId, CaptureRuntimeError> {
        if let Some(active) = &self.active {
            return Err(CaptureRuntimeError::AlreadyActive(active.id));
        }

        let prepared_mic = match self.input_mode {
            CaptureInputMode::DefaultMic => {
                Some(PreparedMicInput::new(self.selected_input.as_ref())?)
            }
            CaptureInputMode::WalOnly => None,
        };
        let id = SessionId::new(Ulid::new());
        let writer = wal::WalWriter::create(&self.sessions_dir, &id.0.to_string())?;
        let input = match prepared_mic {
            Some(prepared) => ActiveCaptureInput::Mic(MicCaptureSession::start(prepared, writer)?),
            None => ActiveCaptureInput::WalOnly(writer),
        };
        self.last_mic_fault = false;
        self.active = Some(ActiveWalSession {
            id,
            input,
            started_ms: at_ms,
        });
        Ok(id)
    }

    pub fn finalize_capture(
        &mut self,
        finalized_ms: u64,
    ) -> Result<CaptureSessionSummary, CaptureRuntimeError> {
        let Some(active) = self.active.take() else {
            return Err(CaptureRuntimeError::NoActiveSession);
        };

        let stopped = active.input.stop()?;
        self.last_mic_fault = stopped.mic_fault || stopped.dropped_input_samples > 0;
        let samples_written = stopped.writer.samples_written();
        let dropped_input_samples = stopped.dropped_input_samples;
        let wal_path = stopped.writer.finalize()?;
        Ok(CaptureSessionSummary {
            id: active.id,
            wal_path,
            samples_written,
            dropped_input_samples,
            started_ms: active.started_ms,
            finalized_ms,
        })
    }

    pub fn discard_capture(
        &mut self,
        discarded_ms: u64,
    ) -> Result<DiscardedCapture, CaptureRuntimeError> {
        let Some(active) = self.active.take() else {
            return Err(CaptureRuntimeError::NoActiveSession);
        };

        let stopped = active.input.stop()?;
        let wal_path = stopped.writer.path().to_path_buf();
        let dropped_input_samples = stopped.dropped_input_samples;
        drop(stopped.writer);
        let removed = wal::zeroize_and_remove_wal(&wal_path)?;

        Ok(DiscardedCapture {
            id: active.id,
            wal_path,
            started_ms: active.started_ms,
            discarded_ms,
            dropped_input_samples,
            removed,
        })
    }
}

trait CaptureSample {
    fn to_capture_f32(self) -> f32;
}

impl CaptureSample for f32 {
    fn to_capture_f32(self) -> f32 {
        self.clamp(-1.0, 1.0)
    }
}

impl CaptureSample for f64 {
    fn to_capture_f32(self) -> f32 {
        (self as f32).clamp(-1.0, 1.0)
    }
}

impl CaptureSample for i8 {
    fn to_capture_f32(self) -> f32 {
        self as f32 / i8::MAX as f32
    }
}

impl CaptureSample for i16 {
    fn to_capture_f32(self) -> f32 {
        self as f32 / i16::MAX as f32
    }
}

impl CaptureSample for i32 {
    fn to_capture_f32(self) -> f32 {
        self as f32 / i32::MAX as f32
    }
}

impl CaptureSample for i64 {
    fn to_capture_f32(self) -> f32 {
        self as f32 / i64::MAX as f32
    }
}

impl CaptureSample for u8 {
    fn to_capture_f32(self) -> f32 {
        (self as f32 - 128.0) / 128.0
    }
}

impl CaptureSample for u16 {
    fn to_capture_f32(self) -> f32 {
        (self as f32 - 32_768.0) / 32_768.0
    }
}

impl CaptureSample for u32 {
    fn to_capture_f32(self) -> f32 {
        (self as f32 - 2_147_483_648.0) / 2_147_483_648.0
    }
}

impl CaptureSample for u64 {
    fn to_capture_f32(self) -> f32 {
        (self as f64 - 9_223_372_036_854_775_808.0) as f32 / 9_223_372_036_854_775_808.0_f32
    }
}

fn choose_input_config(
    device: &cpal::Device,
) -> Result<cpal::SupportedStreamConfig, CaptureRuntimeError> {
    choose_input_config_from_ranges(device.supported_input_configs()?)
}

fn choose_input_config_from_ranges(
    ranges: impl IntoIterator<Item = cpal::SupportedStreamConfigRange>,
) -> Result<cpal::SupportedStreamConfig, CaptureRuntimeError> {
    let target_rate = wal::SAMPLE_RATE;
    let ranges = ranges
        .into_iter()
        .filter(|range| supported_pcm_sample_format(range.sample_format()))
        .collect::<Vec<_>>();

    let mut exact_candidates = ranges
        .iter()
        .filter_map(|range| range.try_with_sample_rate(target_rate))
        .collect::<Vec<_>>();
    exact_candidates.sort_by_key(|config| {
        (
            config.channels() != 1,
            sample_format_priority(config.sample_format()),
            config.channels(),
        )
    });
    if let Some(config) = exact_candidates.into_iter().next() {
        return Ok(config);
    }

    let mut candidates = ranges
        .into_iter()
        .map(recommended_fallback_input_config)
        .collect::<Vec<_>>();
    candidates.sort_by_key(|config| {
        (
            fallback_sample_rate_priority(config.sample_rate()),
            sample_format_priority(config.sample_format()),
            config.channels() != 1,
            config.channels(),
        )
    });
    candidates
        .into_iter()
        .next()
        .ok_or(CaptureRuntimeError::NoSupportedInputConfig(
            wal::SAMPLE_RATE,
        ))
}

fn recommended_fallback_input_config(
    range: cpal::SupportedStreamConfigRange,
) -> cpal::SupportedStreamConfig {
    FALLBACK_INPUT_SAMPLE_RATES
        .into_iter()
        .find_map(|sample_rate| range.try_with_sample_rate(sample_rate))
        .unwrap_or_else(|| range.with_max_sample_rate())
}

fn fallback_sample_rate_priority(sample_rate: cpal::SampleRate) -> (u8, u32) {
    let common_rate_rank = FALLBACK_INPUT_SAMPLE_RATES
        .iter()
        .position(|rate| *rate == sample_rate)
        .map(|index| index as u8)
        .unwrap_or(u8::MAX);
    (common_rate_rank, sample_rate.abs_diff(wal::SAMPLE_RATE))
}

fn supported_pcm_sample_format(sample_format: cpal::SampleFormat) -> bool {
    matches!(
        sample_format,
        cpal::SampleFormat::F32
            | cpal::SampleFormat::F64
            | cpal::SampleFormat::I8
            | cpal::SampleFormat::I16
            | cpal::SampleFormat::I32
            | cpal::SampleFormat::I64
            | cpal::SampleFormat::U8
            | cpal::SampleFormat::U16
            | cpal::SampleFormat::U32
            | cpal::SampleFormat::U64
    )
}

fn sample_format_priority(sample_format: cpal::SampleFormat) -> u8 {
    match sample_format {
        cpal::SampleFormat::F32 => 0,
        cpal::SampleFormat::I16 => 1,
        cpal::SampleFormat::F64 => 2,
        cpal::SampleFormat::I32 => 3,
        cpal::SampleFormat::U16 => 4,
        cpal::SampleFormat::U32 => 5,
        cpal::SampleFormat::I8 => 6,
        cpal::SampleFormat::U8 => 7,
        cpal::SampleFormat::I64 => 8,
        cpal::SampleFormat::U64 => 9,
        _ => 10,
    }
}

fn build_input_stream(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    sample_format: cpal::SampleFormat,
    producer: HeapProd<f32>,
    monitor: Arc<MicMonitor>,
    channels: usize,
) -> Result<cpal::Stream, CaptureRuntimeError> {
    match sample_format {
        cpal::SampleFormat::F32 => {
            build_input_stream_for::<f32>(device, config, producer, monitor, channels)
        }
        cpal::SampleFormat::F64 => {
            build_input_stream_for::<f64>(device, config, producer, monitor, channels)
        }
        cpal::SampleFormat::I8 => {
            build_input_stream_for::<i8>(device, config, producer, monitor, channels)
        }
        cpal::SampleFormat::I16 => {
            build_input_stream_for::<i16>(device, config, producer, monitor, channels)
        }
        cpal::SampleFormat::I32 => {
            build_input_stream_for::<i32>(device, config, producer, monitor, channels)
        }
        cpal::SampleFormat::I64 => {
            build_input_stream_for::<i64>(device, config, producer, monitor, channels)
        }
        cpal::SampleFormat::U8 => {
            build_input_stream_for::<u8>(device, config, producer, monitor, channels)
        }
        cpal::SampleFormat::U16 => {
            build_input_stream_for::<u16>(device, config, producer, monitor, channels)
        }
        cpal::SampleFormat::U32 => {
            build_input_stream_for::<u32>(device, config, producer, monitor, channels)
        }
        cpal::SampleFormat::U64 => {
            build_input_stream_for::<u64>(device, config, producer, monitor, channels)
        }
        sample_format => Err(CaptureRuntimeError::UnsupportedSampleFormat(sample_format)),
    }
}

fn build_input_stream_for<T>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    mut producer: HeapProd<f32>,
    monitor: Arc<MicMonitor>,
    channels: usize,
) -> Result<cpal::Stream, CaptureRuntimeError>
where
    T: cpal::SizedSample + CaptureSample + Copy + Send + 'static,
{
    let errors = Arc::clone(&monitor);
    let err_fn = move |_| errors.fault.store(true, Ordering::Release);
    let mut gate = PacketGate::default();
    let stream = device.build_input_stream(
        config,
        move |data: &[T], info| {
            gate.push(data, channels, info.timestamp(), &monitor, &mut producer);
        },
        err_fn,
        None,
    )?;
    Ok(stream)
}

fn push_interleaved_mono<T>(
    data: &[T],
    channels: usize,
    producer: &mut HeapProd<f32>,
    dropped_input_samples: &AtomicU64,
) where
    T: CaptureSample + Copy,
{
    if channels == 0 {
        return;
    }

    for frame in data.chunks(channels) {
        let mut sum = 0.0;
        for sample in frame {
            sum += sample.to_capture_f32();
        }
        let mono = sum / frame.len() as f32;
        if producer.try_push(mono).is_err() {
            dropped_input_samples.fetch_add(1, Ordering::Relaxed);
        }
    }
}

fn spawn_drain_thread(
    mut consumer: HeapCons<f32>,
    mut writer: wal::WalWriter,
    stop: Arc<AtomicBool>,
    mut drain: WalDrain,
    monitor: Arc<MicMonitor>,
) -> JoinHandle<Result<wal::WalWriter, DrainError>> {
    thread::spawn(move || {
        let mut scratch = vec![0.0; DRAIN_CHUNK_SAMPLES];
        let mut meter = MicMeter::new(monitor);
        loop {
            // A final empty read must happen *after* the producer stopped.
            let finishing = stop.load(Ordering::Acquire);
            let n = consumer.pop_slice(&mut scratch);
            if n > 0 {
                drain.append(&mut writer, &scratch[..n], &mut meter)?;
                continue;
            }

            if finishing {
                break;
            }

            thread::sleep(DRAIN_IDLE_SLEEP);
        }
        drain.finish(&mut writer, &mut meter)?;
        Ok(writer)
    })
}

enum WalDrain {
    Passthrough,
    Resampling(Box<ResamplingWalDrain>),
}

impl WalDrain {
    fn new(source_sample_rate: cpal::SampleRate) -> Result<Self, CaptureRuntimeError> {
        if source_sample_rate == wal::SAMPLE_RATE {
            return Ok(Self::Passthrough);
        }

        Ok(Self::Resampling(Box::new(ResamplingWalDrain::new(
            source_sample_rate,
        )?)))
    }

    fn append(
        &mut self,
        writer: &mut wal::WalWriter,
        samples: &[f32],
        meter: &mut MicMeter,
    ) -> Result<(), DrainError> {
        match self {
            Self::Passthrough => {
                writer.append(samples)?;
                meter.append(samples);
                Ok(())
            }
            Self::Resampling(drain) => drain.append(writer, samples, meter),
        }
    }

    fn finish(
        &mut self,
        writer: &mut wal::WalWriter,
        meter: &mut MicMeter,
    ) -> Result<(), DrainError> {
        match self {
            Self::Passthrough => Ok(()),
            Self::Resampling(drain) => drain.finish(writer, meter),
        }
    }
}

struct ResamplingWalDrain {
    resampler: Fft<f32>,
    input_buffer: Vec<f32>,
    output_buffer: Vec<f32>,
    processed_any: bool,
}

impl ResamplingWalDrain {
    fn new(
        source_sample_rate: cpal::SampleRate,
    ) -> Result<Self, rubato::ResamplerConstructionError> {
        let resampler = Fft::<f32>::new(
            source_sample_rate as usize,
            wal::SAMPLE_RATE as usize,
            DRAIN_CHUNK_SAMPLES,
            2,
            1,
            FixedSync::Input,
        )?;
        Ok(Self {
            resampler,
            input_buffer: Vec::with_capacity(DRAIN_CHUNK_SAMPLES * 2),
            output_buffer: Vec::new(),
            processed_any: false,
        })
    }

    fn append(
        &mut self,
        writer: &mut wal::WalWriter,
        samples: &[f32],
        meter: &mut MicMeter,
    ) -> Result<(), DrainError> {
        self.input_buffer.extend_from_slice(samples);
        while self.input_buffer.len() >= self.resampler.input_frames_next() {
            self.process_next(writer, None, meter)?;
        }
        Ok(())
    }

    fn finish(
        &mut self,
        writer: &mut wal::WalWriter,
        meter: &mut MicMeter,
    ) -> Result<(), DrainError> {
        if self.processed_any || !self.input_buffer.is_empty() {
            self.process_next(writer, Some(self.input_buffer.len()), meter)?;
        }
        Ok(())
    }

    fn process_next(
        &mut self,
        writer: &mut wal::WalWriter,
        partial_len: Option<usize>,
        meter: &mut MicMeter,
    ) -> Result<(), DrainError> {
        let input_frames = partial_len.unwrap_or_else(|| self.resampler.input_frames_next());
        let output_frames = self.resampler.output_frames_next();
        self.output_buffer.resize(output_frames, 0.0);

        let input = InterleavedSlice::new(&self.input_buffer, 1, input_frames)?;
        let mut output = InterleavedSlice::new_mut(&mut self.output_buffer, 1, output_frames)?;
        let indexing = partial_len.map(|partial_len| Indexing {
            input_offset: 0,
            output_offset: 0,
            partial_len: Some(partial_len),
            active_channels_mask: None,
        });
        let (input_consumed, output_written) =
            self.resampler
                .process_into_buffer(&input, &mut output, indexing.as_ref())?;

        writer.append(&self.output_buffer[..output_written])?;
        meter.append(&self.output_buffer[..output_written]);
        let consumed = if partial_len.is_some() {
            self.input_buffer.len()
        } else {
            input_consumed.min(self.input_buffer.len())
        };
        self.input_buffer.drain(..consumed);
        self.processed_any = true;
        Ok(())
    }
}

/// Placeholder entry point for the capture stage. Returns the event(s) it
/// emits once implemented.
pub fn stage() -> SessionEvent {
    todo!("audio: implement capture per apps/desktop/src-tauri/src/audio/AGENTS.md")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp() -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "kaydence-capture-runtime-test-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn input_range(
        channels: cpal::ChannelCount,
        min_sample_rate: cpal::SampleRate,
        max_sample_rate: cpal::SampleRate,
        sample_format: cpal::SampleFormat,
    ) -> cpal::SupportedStreamConfigRange {
        cpal::SupportedStreamConfigRange::new(
            channels,
            min_sample_rate,
            max_sample_rate,
            cpal::SupportedBufferSize::Unknown,
            sample_format,
        )
    }

    #[test]
    fn input_config_prefers_native_wal_rate_when_available() {
        let config = choose_input_config_from_ranges([
            input_range(2, 48_000, 48_000, cpal::SampleFormat::F32),
            input_range(
                1,
                wal::SAMPLE_RATE,
                wal::SAMPLE_RATE,
                cpal::SampleFormat::I16,
            ),
        ])
        .unwrap();

        assert_eq!(config.sample_rate(), wal::SAMPLE_RATE);
        assert_eq!(config.channels(), 1);
        assert_eq!(config.sample_format(), cpal::SampleFormat::I16);
    }

    #[test]
    fn input_config_falls_back_to_common_device_rate() {
        let config = choose_input_config_from_ranges([
            input_range(1, 96_000, 96_000, cpal::SampleFormat::F32),
            input_range(2, 44_100, 48_000, cpal::SampleFormat::I16),
        ])
        .unwrap();

        assert_eq!(config.sample_rate(), 48_000);
        assert_eq!(config.channels(), 2);
        assert_eq!(config.sample_format(), cpal::SampleFormat::I16);
    }

    #[test]
    fn input_config_rejects_non_pcm_ranges() {
        let err = choose_input_config_from_ranges([input_range(
            1,
            48_000,
            48_000,
            cpal::SampleFormat::I24,
        )])
        .unwrap_err();

        assert!(matches!(
            err,
            CaptureRuntimeError::NoSupportedInputConfig(rate) if rate == wal::SAMPLE_RATE
        ));
    }

    #[test]
    fn start_capture_creates_a_wal_session_under_app_data() {
        let app_data = tmp();
        let mut runtime = WalCaptureRuntime::new_wal_only(&app_data);

        let id = runtime.start_capture(10).unwrap();
        let path = app_data.join("sessions").join(format!("{}.wav", id.0));

        assert_eq!(runtime.active_session_id(), Some(id));
        assert_eq!(runtime.sessions_dir(), app_data.join("sessions"));
        assert!(path.exists());
        assert_eq!(&std::fs::read(path).unwrap()[0..4], b"RIFF");
        let _ = std::fs::remove_dir_all(app_data);
    }

    #[test]
    fn finalize_capture_patches_and_reports_the_wal() {
        let app_data = tmp();
        let mut runtime = WalCaptureRuntime::new_wal_only(&app_data);
        let id = runtime.start_capture(10).unwrap();

        let summary = runtime.finalize_capture(400).unwrap();

        assert_eq!(summary.id, id);
        assert_eq!(summary.started_ms, 10);
        assert_eq!(summary.finalized_ms, 400);
        assert_eq!(summary.samples_written, 0);
        assert_eq!(summary.dropped_input_samples, 0);
        assert!(runtime.active_session_id().is_none());
        let event = summary.audio_persisted_event();
        assert_eq!(event.session_id(), id);
        assert!(summary.wal_path.exists());
        let _ = std::fs::remove_dir_all(app_data);
    }

    #[test]
    fn discard_capture_removes_the_short_tap_wal() {
        let app_data = tmp();
        let mut runtime = WalCaptureRuntime::new_wal_only(&app_data);
        let id = runtime.start_capture(0).unwrap();
        let path = app_data.join("sessions").join(format!("{}.wav", id.0));
        assert!(path.exists());

        let discarded = runtime.discard_capture(100).unwrap();

        assert_eq!(discarded.id, id);
        assert!(discarded.removed);
        assert_eq!(discarded.dropped_input_samples, 0);
        assert!(!path.exists());
        assert!(runtime.active_session_id().is_none());
        let _ = std::fs::remove_dir_all(app_data);
    }

    #[test]
    fn double_start_is_refused_while_wal_is_active() {
        let app_data = tmp();
        let mut runtime = WalCaptureRuntime::new_wal_only(&app_data);
        let id = runtime.start_capture(0).unwrap();

        let err = runtime.start_capture(10).unwrap_err();

        assert!(matches!(err, CaptureRuntimeError::AlreadyActive(active) if active == id));
        let _ = std::fs::remove_dir_all(app_data);
    }

    #[test]
    fn pause_excludes_muted_and_late_packets_from_the_wal() {
        let data = tmp();
        let writer = wal::WalWriter::create(&data.join("sessions"), "01MUTE").unwrap();
        let monitor = Arc::new(MicMonitor::new("fixture".into()));
        let (mut producer, consumer) = HeapRb::<f32>::new(16).split();
        let mut gate = PacketGate::default();
        let mut feed = |sample: f32, capture: i64, callback: i64| {
            let stamp = cpal::InputStreamTimestamp {
                capture: cpal::StreamInstant::new(capture, 0),
                callback: cpal::StreamInstant::new(callback, 0),
            };
            gate.push(&[sample], 1, stamp, &monitor, &mut producer);
        };
        feed(0.25, 0, 1);
        monitor.set_paused(true);
        feed(0.9, 1, 2);
        assert!(monitor.status().paused);
        monitor.set_paused(false);
        feed(0.9, 2, 4); // boundary packet
        feed(0.9, 3, 5); // stale driver queue
        assert!(!monitor.status().received);
        feed(0.5, 6, 7);
        monitor.set_paused(true);
        monitor.set_paused(false); // even if no callback saw the muted state
        feed(0.9, 7, 9);
        feed(0.75, 10, 11);
        // A late driver packet cannot revive an ended recording, even
        // when the UI toggles pause while a final focus probe is blocked.
        monitor.cutoff.close();
        feed(0.9, 11, 12);
        monitor.set_paused(true);
        monitor.set_paused(false);
        feed(0.9, 12, 13);
        feed(0.9, 14, 15);
        assert_eq!(monitor.status().dropped_input_samples, 0);

        let writer = spawn_drain_thread(
            consumer,
            writer,
            Arc::new(AtomicBool::new(true)),
            WalDrain::Passthrough,
            monitor,
        )
        .join()
        .unwrap()
        .unwrap();
        let samples = wal::read_samples(&writer.finalize().unwrap())
            .unwrap()
            .samples;
        assert_eq!(samples.len(), 3);
        for (actual, expected) in samples.iter().zip([0.25, 0.5, 0.75]) {
            assert!((actual - expected).abs() < 0.001);
        }
        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn mic_status_distinguishes_waiting_quiet_speech_pause_and_faults() {
        let monitor = Arc::new(MicMonitor::new("fixture".into()));
        let mut meter = MicMeter::new(Arc::clone(&monitor));
        assert!(!monitor.status().received);
        monitor.received_epoch.store(0, Ordering::Release);
        meter.append(&[0.0; 2_048]);
        let quiet = monitor.status();
        assert!(quiet.received && !quiet.speech && !quiet.fault);
        meter.append(&vad::test_voiced_samples(4096, 0.04));
        assert!(monitor.status().speech);
        meter.append(&[0.0; 8_192]);
        assert!(!monitor.status().speech);
        assert!(meter.window.len() <= 6_144);
        monitor.set_paused(true);
        assert!(!monitor.observe_stall(MIC_STALL_MS * 3));
        monitor.set_paused(false);
        assert!(!monitor.status().received);
        assert!(monitor.observe_stall(monitor.elapsed_ms() + MIC_STALL_MS));
        assert!(monitor.status().fault); // retained even if packets resume
    }

    #[test]
    fn last_packet_is_checked_against_the_input_cutoff_even_after_a_long_lookup() {
        for (end, lost) in [(MIC_STALL_MS - 1, false), (MIC_STALL_MS, true)] {
            let monitor = MicMonitor::new("fixture".into());
            monitor.cutoff.end_ms.store(end, Ordering::Release);
            assert_eq!(monitor.observe_stall(MIC_STALL_MS * 3), lost);
        }
    }

    #[test]
    fn packet_loss_or_device_errors_each_block_delivery() {
        let monitor = MicMonitor::new("fixture".into());
        monitor.dropped.store(1, Ordering::Release);
        assert!(monitor.status().fault);
        let monitor = MicMonitor::new("fixture".into());
        monitor.fault.store(true, Ordering::Release);
        assert!(monitor.status().fault);
    }

    #[test]
    fn input_callback_downmixes_without_blocking_and_counts_overflow() {
        let rb = HeapRb::<f32>::new(2);
        let (mut producer, mut consumer) = rb.split();
        let dropped = AtomicU64::new(0);

        push_interleaved_mono(
            &[1.0f32, 0.0, 0.5, -0.5, 0.25, 0.75],
            2,
            &mut producer,
            &dropped,
        );

        assert_eq!(consumer.try_pop(), Some(0.5));
        assert_eq!(consumer.try_pop(), Some(0.0));
        assert_eq!(consumer.try_pop(), None);
        assert_eq!(dropped.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn drain_thread_appends_ring_samples_to_wal() {
        let app_data = tmp();
        let dir = app_data.join("sessions");
        let writer = wal::WalWriter::create(&dir, "01DRAIN").unwrap();
        let rb = HeapRb::<f32>::new(8);
        let (mut producer, consumer) = rb.split();
        for sample in [0.25f32, 0.5, -0.25] {
            producer.try_push(sample).unwrap();
        }
        drop(producer);
        let stop = Arc::new(AtomicBool::new(true));

        let drain = WalDrain::new(wal::SAMPLE_RATE).unwrap();
        let handle = spawn_drain_thread(
            consumer,
            writer,
            stop,
            drain,
            Arc::new(MicMonitor::new(String::new())),
        );
        let writer = handle.join().unwrap().unwrap();

        assert_eq!(writer.samples_written(), 3);
        let path = writer.finalize().unwrap();
        let recovered = wal::recover(&path).unwrap();
        assert_eq!(recovered.samples, 3);
        let _ = std::fs::remove_dir_all(app_data);
    }

    #[test]
    fn drain_resamples_native_input_rate_to_wal_rate() {
        let app_data = tmp();
        let dir = app_data.join("sessions");
        let mut writer = wal::WalWriter::create(&dir, "01RESAMPLE").unwrap();
        let mut drain = WalDrain::new(48_000).unwrap();
        let samples = vec![0.25f32; 4_800];

        let mut meter = MicMeter::new(Arc::new(MicMonitor::new(String::new())));
        drain.append(&mut writer, &samples, &mut meter).unwrap();
        drain.finish(&mut writer, &mut meter).unwrap();

        let samples_written = writer.samples_written();
        assert!(samples_written > 1_200);
        assert!(samples_written < 2_200);
        let path = writer.finalize().unwrap();
        let recovered = wal::recover(&path).unwrap();
        assert_eq!(recovered.samples, samples_written);
        let _ = std::fs::remove_dir_all(app_data);
    }
}
