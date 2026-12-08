//! Recognize: chunks -> streaming Partial(text) -> RawFinal(text). Parakeet CPU + Whisper GPU behind the AsrEngine trait (ADR-0002).
//!
//! This module owns the dependency-free ASR contract and fallback policy. Model
//! adapters (Parakeet, Whisper, BYOK) plug in later; the contract is testable
//! now without pretending that model inference exists.
#![allow(dead_code)]

use crate::events::{SessionEvent, SessionId};
use std::path::PathBuf;
use std::time::{Duration, Instant};

#[cfg(feature = "asr-whisper")]
mod whisper;

#[cfg(feature = "asr-onnx")]
mod onnx;

pub const DEFAULT_NO_SPEECH_REJECT_THRESHOLD: f32 = 0.80;

/// Default idle TTL before resident decoding scratch buffers (`WhisperState`,
/// ~88.6 MB on `base.en-q5_1`) are evicted after the last dictation (ADR-0026).
pub const DEFAULT_IDLE_STATE_TTL: Duration = Duration::from_secs(90);

/// Shorter idle TTL for oversized opt-in quality models (`large-v3-turbo`,
/// 573.4 MB weights + 428.3 MB decoding state) so resident footprint returns
/// well under the `<= 250 MB` charter ceiling at rest (ADR-0024, ADR-0026).
pub const OVERSIZED_MODEL_IDLE_TTL: Duration = Duration::from_secs(30);

/// Artifact-size ceiling (`180 MiB`) separating standard resident P1 default
/// models (`base.en-q5_1` = 59.7 MB) from oversized opt-in models
/// (`large-v3-turbo` = 573.4 MB) whose model context must also unload on idle.
pub const DEFAULT_RESIDENT_MODEL_CAP_BYTES: u64 = 180 * 1024 * 1024;

/// Configurable idle residency policy for stateful local ASR adapters (ADR-0026).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IdleResidencyPolicy {
    /// Evict resident per-pass scratch/KV state once idle duration reaches this
    /// threshold. `None` keeps state permanently resident while selected.
    pub state_idle_ttl: Option<Duration>,
    /// Models strictly larger than this byte cap also unload their model weights
    /// context on idle eviction so idle RAM honors the `<= 250 MB` budget.
    pub resident_model_cap_bytes: u64,
}

impl Default for IdleResidencyPolicy {
    fn default() -> Self {
        Self {
            state_idle_ttl: Some(DEFAULT_IDLE_STATE_TTL),
            resident_model_cap_bytes: DEFAULT_RESIDENT_MODEL_CAP_BYTES,
        }
    }
}

impl IdleResidencyPolicy {
    /// Select the default ADR-0026 idle policy for an artifact's verified byte size.
    pub fn for_artifact_size(artifact_size_bytes: u64) -> Self {
        let ttl = if artifact_size_bytes > DEFAULT_RESIDENT_MODEL_CAP_BYTES {
            OVERSIZED_MODEL_IDLE_TTL
        } else {
            DEFAULT_IDLE_STATE_TTL
        };
        Self {
            state_idle_ttl: Some(ttl),
            resident_model_cap_bytes: DEFAULT_RESIDENT_MODEL_CAP_BYTES,
        }
    }

    /// Construct an explicit policy with custom TTL and resident byte cap.
    pub fn with_ttl(state_idle_ttl: Option<Duration>, resident_model_cap_bytes: u64) -> Self {
        Self {
            state_idle_ttl,
            resident_model_cap_bytes,
        }
    }

    /// Keep decoding state and weights permanently resident (zero eviction).
    pub fn never_evict() -> Self {
        Self {
            state_idle_ttl: None,
            resident_model_cap_bytes: u64::MAX,
        }
    }

    /// Pure clock check: returns `true` when `last_active` exists and at least
    /// `state_idle_ttl` has elapsed at `now`.
    pub fn should_evict_state(&self, last_active: Option<Instant>, now: Instant) -> bool {
        match (self.state_idle_ttl, last_active) {
            (Some(ttl), Some(active_at)) => now.saturating_duration_since(active_at) >= ttl,
            _ => false,
        }
    }

    /// Pure size check: returns `true` when the model exceeds the resident cap
    /// and must unload its weights context alongside its decoding state.
    pub fn should_evict_context(&self, artifact_size_bytes: u64) -> bool {
        artifact_size_bytes > self.resident_model_cap_bytes
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EngineLane {
    ByokCloud,
    LocalGpu,
    LocalCpu,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AsrRequest {
    pub id: SessionId,
    pub sample_rate: u32,
    pub start_sample: u64,
    pub samples: Vec<f32>,
    pub dictionary_hints: Vec<String>,
}

impl AsrRequest {
    pub fn new(
        id: SessionId,
        sample_rate: u32,
        start_sample: u64,
        samples: Vec<f32>,
        dictionary_hints: Vec<String>,
    ) -> Self {
        Self {
            id,
            sample_rate,
            start_sample,
            samples,
            dictionary_hints,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartialTranscript {
    pub text: String,
    pub t_lag_ms: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AsrTranscript {
    pub partials: Vec<PartialTranscript>,
    pub final_text: String,
    pub no_speech_probability: Option<f32>,
}

impl AsrTranscript {
    pub fn raw(final_text: impl Into<String>) -> Self {
        Self {
            partials: Vec::new(),
            final_text: final_text.into(),
            no_speech_probability: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum AsrError {
    Unavailable(String),
    Timeout { after_ms: u64 },
    Inference(String),
    EmptyTranscript,
    NoSpeech { probability: f32, threshold: f32 },
    AllEnginesFailed { failures: Vec<String> },
}

impl std::fmt::Display for AsrError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unavailable(reason) => write!(f, "engine unavailable: {reason}"),
            Self::Timeout { after_ms } => write!(f, "engine timed out after {after_ms} ms"),
            Self::Inference(reason) => write!(f, "engine inference failed: {reason}"),
            Self::EmptyTranscript => write!(f, "engine returned an empty transcript"),
            Self::NoSpeech {
                probability,
                threshold,
            } => write!(
                f,
                "engine rejected likely no-speech final: probability {probability:.2}, threshold {threshold:.2}"
            ),
            Self::AllEnginesFailed { failures } if failures.is_empty() => {
                write!(f, "all configured ASR engines failed")
            }
            Self::AllEnginesFailed { failures } => write!(
                f,
                "all configured ASR engines failed: {}",
                failures.join("; ")
            ),
        }
    }
}

impl std::error::Error for AsrError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AsrWarmup {
    NotRequired,
    Ready,
}

pub trait AsrEngine {
    fn lane(&self) -> EngineLane;

    fn warm_up(&mut self) -> Result<AsrWarmup, AsrError> {
        Ok(AsrWarmup::NotRequired)
    }

    fn transcribe(&mut self, request: &AsrRequest) -> Result<AsrTranscript, AsrError>;

    /// Evict resident decoding buffers (and oversized model contexts) if the
    /// engine has been idle past its configured [`IdleResidencyPolicy`] at `now`.
    /// Returns `true` when resident memory was released.
    fn evict_if_idle(&mut self, _now: Instant) -> bool {
        false
    }

    /// Immediately release resident idle decoding state (and oversized model
    /// weights if governed by policy), regardless of elapsed time.
    fn evict_idle_state(&mut self) -> bool {
        false
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct EngineAttempt {
    pub lane: EngineLane,
    pub outcome: EngineAttemptOutcome,
}

#[derive(Debug, Clone, PartialEq)]
pub enum EngineAttemptOutcome {
    Succeeded,
    Failed(AsrError),
}

#[derive(Debug, Clone, PartialEq)]
pub struct EngineRun {
    pub lane: EngineLane,
    pub attempts: Vec<EngineAttempt>,
    pub transcript: AsrTranscript,
    pub events: Vec<SessionEvent>,
}

pub struct EngineStack {
    engines: Vec<Box<dyn AsrEngine + Send>>,
    warmup_failures: Vec<Option<AsrError>>,
    no_speech_threshold: f32,
}

impl EngineStack {
    pub fn new(engines: Vec<Box<dyn AsrEngine + Send>>) -> Self {
        let engine_count = engines.len();
        Self {
            engines,
            warmup_failures: vec![None; engine_count],
            no_speech_threshold: DEFAULT_NO_SPEECH_REJECT_THRESHOLD,
        }
    }

    pub fn empty() -> Self {
        Self::new(Vec::new())
    }

    pub fn with_no_speech_threshold(mut self, threshold: f32) -> Self {
        self.no_speech_threshold = threshold;
        self
    }

    pub fn warm_up(&mut self) -> Result<Option<EngineLane>, AsrError> {
        let mut failures = Vec::new();
        self.warmup_failures.fill(None);

        for (index, engine) in self.engines.iter_mut().enumerate() {
            let lane = engine.lane();
            match engine.warm_up() {
                Ok(AsrWarmup::Ready) => return Ok(Some(lane)),
                Ok(AsrWarmup::NotRequired) => {}
                Err(err) => {
                    failures.push(format!("{}: {err}", engine_lane_label(lane)));
                    self.warmup_failures[index] = Some(err);
                }
            }
        }

        if failures.is_empty() {
            Ok(None)
        } else {
            Err(AsrError::AllEnginesFailed { failures })
        }
    }

    pub fn transcribe(&mut self, request: &AsrRequest) -> Result<EngineRun, AsrError> {
        let mut attempts = Vec::new();
        let mut failures = Vec::new();

        for (index, engine) in self.engines.iter_mut().enumerate() {
            let lane = engine.lane();
            if let Some(err) = self.warmup_failures[index].clone() {
                failures.push(format!("{}: {err}", engine_lane_label(lane)));
                attempts.push(EngineAttempt {
                    lane,
                    outcome: EngineAttemptOutcome::Failed(err),
                });
                continue;
            }
            match engine.transcribe(request) {
                Ok(transcript) => {
                    let events =
                        transcript_events(request.id, &transcript, self.no_speech_threshold)?;
                    attempts.push(EngineAttempt {
                        lane,
                        outcome: EngineAttemptOutcome::Succeeded,
                    });
                    return Ok(EngineRun {
                        lane,
                        attempts,
                        transcript,
                        events,
                    });
                }
                Err(err) => {
                    failures.push(format!("{}: {err}", engine_lane_label(lane)));
                    attempts.push(EngineAttempt {
                        lane,
                        outcome: EngineAttemptOutcome::Failed(err),
                    });
                }
            }
        }

        Err(AsrError::AllEnginesFailed { failures })
    }

    /// Sweep all engines in the stack and evict resident state for any engine
    /// whose idle duration at `now` exceeds its [`IdleResidencyPolicy`].
    /// Returns the number of engines that released resident memory.
    pub fn evict_if_idle(&mut self, now: Instant) -> usize {
        self.engines
            .iter_mut()
            .map(|engine| usize::from(engine.evict_if_idle(now)))
            .sum()
    }

    /// Immediately release idle decoding buffers across all engines in the stack.
    /// Returns the number of engines that released resident memory.
    pub fn evict_idle_state(&mut self) -> usize {
        self.engines
            .iter_mut()
            .map(|engine| usize::from(engine.evict_idle_state()))
            .sum()
    }
}

pub struct PendingLocalAsrEngine {
    lane: EngineLane,
    selected_model_id: Option<String>,
}

impl PendingLocalAsrEngine {
    pub fn boxed(lane: EngineLane, selected_model_id: Option<&str>) -> Box<dyn AsrEngine + Send> {
        Box::new(Self {
            lane,
            selected_model_id: selected_model_id.map(str::to_string),
        })
    }
}

impl AsrEngine for PendingLocalAsrEngine {
    fn lane(&self) -> EngineLane {
        self.lane
    }

    fn transcribe(&mut self, _request: &AsrRequest) -> Result<AsrTranscript, AsrError> {
        let model = self.selected_model_id.as_deref().unwrap_or("none selected");
        Err(AsrError::Unavailable(format!(
            "local ASR adapter is not loaded yet for selected model '{model}'"
        )))
    }
}

pub fn pending_local_asr_stack(lane: EngineLane, selected_model_id: Option<&str>) -> EngineStack {
    EngineStack::new(vec![PendingLocalAsrEngine::boxed(lane, selected_model_id)])
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalAsrAdapterSpec {
    pub model_id: String,
    pub lane: EngineLane,
    pub runtime: String,
    pub artifact_path: PathBuf,
    pub artifact_size_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocalAsrAdapterState {
    Pending {
        selected_model_id: Option<String>,
        lane: EngineLane,
    },
    Blocked {
        selected_model_id: Option<String>,
        lane: EngineLane,
        reason: String,
    },
    VerifiedArtifact {
        spec: LocalAsrAdapterSpec,
    },
}

impl LocalAsrAdapterState {
    fn lane(&self) -> EngineLane {
        match self {
            Self::Pending { lane, .. } | Self::Blocked { lane, .. } => *lane,
            Self::VerifiedArtifact { spec } => spec.lane,
        }
    }
}

pub fn local_asr_stack(state: LocalAsrAdapterState) -> EngineStack {
    let policy = match &state {
        LocalAsrAdapterState::VerifiedArtifact { spec } => {
            IdleResidencyPolicy::for_artifact_size(spec.artifact_size_bytes)
        }
        _ => IdleResidencyPolicy::default(),
    };
    local_asr_stack_with_idle_policy(state, policy)
}

pub fn local_asr_stack_with_idle_policy(
    state: LocalAsrAdapterState,
    policy: IdleResidencyPolicy,
) -> EngineStack {
    #[cfg(not(feature = "asr-whisper"))]
    let _ = policy;

    // With the `asr-whisper` feature, a verified whisper.cpp artifact routes to
    // the real adapter (ADR-0014); every other case keeps the honest
    // pending/blocked engine. Default builds are unchanged.
    #[cfg(feature = "asr-whisper")]
    {
        if let LocalAsrAdapterState::VerifiedArtifact { spec } = &state {
            if spec.runtime == "whisper.cpp" {
                let engines = whisper_adapter_specs(spec, whisper_acceleration_compiled())
                    .into_iter()
                    .map(|lane_spec| {
                        whisper::WhisperCppEngine::boxed_with_policy(lane_spec, policy)
                    })
                    .collect();
                return EngineStack::new(engines);
            }
        }
    }
    // ONNX CTC lane (ADR-0016), the ADR-0002 hedge. Single CPU engine — do NOT
    // reuse whisper_adapter_specs (its GPU->(GPU,CPU) pairing would fabricate a
    // GPU engine this build cannot honor). Lane honesty: a requested GPU lane
    // stays LocalCpu until an accel EP is compiled + selected here.
    #[cfg(feature = "asr-onnx")]
    {
        if let LocalAsrAdapterState::VerifiedArtifact { spec } = &state {
            if spec.runtime == "onnxruntime" {
                return EngineStack::new(vec![onnx::OnnxCtcEngine::boxed(spec.clone())]);
            }
        }
    }
    EngineStack::new(vec![LocalAsrAdapterEngine::boxed(state)])
}

#[cfg(feature = "asr-whisper")]
fn whisper_acceleration_compiled() -> bool {
    cfg!(feature = "asr-whisper-metal")
}

#[cfg(feature = "asr-whisper")]
fn whisper_adapter_specs(
    requested: &LocalAsrAdapterSpec,
    acceleration_compiled: bool,
) -> Vec<LocalAsrAdapterSpec> {
    if requested.lane != EngineLane::LocalGpu {
        return vec![requested.clone()];
    }

    let mut cpu = requested.clone();
    cpu.lane = EngineLane::LocalCpu;
    if acceleration_compiled {
        vec![requested.clone(), cpu]
    } else {
        vec![cpu]
    }
}

struct LocalAsrAdapterEngine {
    state: LocalAsrAdapterState,
}

impl LocalAsrAdapterEngine {
    fn boxed(state: LocalAsrAdapterState) -> Box<dyn AsrEngine + Send> {
        Box::new(Self { state })
    }
}

impl AsrEngine for LocalAsrAdapterEngine {
    fn lane(&self) -> EngineLane {
        self.state.lane()
    }

    fn transcribe(&mut self, _request: &AsrRequest) -> Result<AsrTranscript, AsrError> {
        match &self.state {
            LocalAsrAdapterState::Pending {
                selected_model_id: Some(model),
                ..
            } => Err(AsrError::Unavailable(format!(
                "local ASR adapter is waiting for a verified artifact for selected model '{model}'"
            ))),
            LocalAsrAdapterState::Pending {
                selected_model_id: None,
                ..
            } => Err(AsrError::Unavailable(
                "local ASR adapter is waiting for a selected model".to_string(),
            )),
            LocalAsrAdapterState::Blocked {
                selected_model_id,
                reason,
                ..
            } => {
                let model = selected_model_id.as_deref().unwrap_or("none selected");
                Err(AsrError::Unavailable(format!(
                    "selected ASR model '{model}' is not runtime-ready: {reason}"
                )))
            }
            LocalAsrAdapterState::VerifiedArtifact { spec } => {
                Err(AsrError::Unavailable(format!(
                    "verified {} ASR artifact for selected model '{}' is ready at {} ({} bytes), but the runtime adapter is not implemented yet",
                    spec.runtime,
                    spec.model_id,
                    spec.artifact_path.display(),
                    spec.artifact_size_bytes
                )))
            }
        }
    }
}

fn engine_lane_label(lane: EngineLane) -> &'static str {
    match lane {
        EngineLane::ByokCloud => "byok_cloud",
        EngineLane::LocalGpu => "local_gpu",
        EngineLane::LocalCpu => "local_cpu",
    }
}

pub fn transcript_events(
    id: SessionId,
    transcript: &AsrTranscript,
    no_speech_threshold: f32,
) -> Result<Vec<SessionEvent>, AsrError> {
    if transcript
        .no_speech_probability
        .is_some_and(|probability| probability >= no_speech_threshold)
    {
        return Err(AsrError::NoSpeech {
            probability: transcript.no_speech_probability.unwrap_or_default(),
            threshold: no_speech_threshold,
        });
    }

    if transcript.final_text.trim().is_empty() {
        return Err(AsrError::EmptyTranscript);
    }

    let mut events = transcript
        .partials
        .iter()
        .map(|partial| SessionEvent::Partial {
            id,
            text: partial.text.clone(),
            t_lag_ms: partial.t_lag_ms,
        })
        .collect::<Vec<_>>();
    events.push(SessionEvent::RawFinal {
        id,
        text: transcript.final_text.clone(),
    });
    Ok(events)
}

/// Placeholder entry point for the `engine` stage. Returns the event(s) it emits
/// once implemented.
pub fn stage() -> SessionEvent {
    todo!("engine: implement per apps/desktop/src-tauri/src/engine/AGENTS.md")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use ulid::Ulid;

    fn session_id() -> SessionId {
        SessionId::new(Ulid::new())
    }

    fn request(id: SessionId) -> AsrRequest {
        AsrRequest::new(
            id,
            16_000,
            0,
            vec![0.1, 0.2, 0.1],
            vec!["Kaydence".to_string()],
        )
    }

    #[derive(Clone)]
    struct ScriptedEngine {
        lane: EngineLane,
        result: Result<AsrTranscript, AsrError>,
    }

    impl ScriptedEngine {
        fn boxed(
            lane: EngineLane,
            result: Result<AsrTranscript, AsrError>,
        ) -> Box<dyn AsrEngine + Send> {
            Box::new(Self { lane, result })
        }
    }

    impl AsrEngine for ScriptedEngine {
        fn lane(&self) -> EngineLane {
            self.lane
        }

        fn transcribe(&mut self, _request: &AsrRequest) -> Result<AsrTranscript, AsrError> {
            self.result.clone()
        }
    }

    struct WarmupEngine {
        lane: EngineLane,
        result: Result<AsrWarmup, AsrError>,
        calls: Arc<Mutex<u32>>,
    }

    impl WarmupEngine {
        fn boxed(
            lane: EngineLane,
            result: Result<AsrWarmup, AsrError>,
            calls: Arc<Mutex<u32>>,
        ) -> Box<dyn AsrEngine + Send> {
            Box::new(Self {
                lane,
                result,
                calls,
            })
        }
    }

    impl AsrEngine for WarmupEngine {
        fn lane(&self) -> EngineLane {
            self.lane
        }

        fn warm_up(&mut self) -> Result<AsrWarmup, AsrError> {
            *self.calls.lock().unwrap() += 1;
            self.result.clone()
        }

        fn transcribe(&mut self, _request: &AsrRequest) -> Result<AsrTranscript, AsrError> {
            assert!(
                self.result.is_ok(),
                "an engine disabled by failed warmup must not be retried on the hot path"
            );
            Ok(AsrTranscript::raw("warm engine"))
        }
    }

    #[test]
    fn transcript_maps_partials_before_raw_final() {
        let id = session_id();
        let transcript = AsrTranscript {
            partials: vec![
                PartialTranscript {
                    text: "hello".to_string(),
                    t_lag_ms: 120,
                },
                PartialTranscript {
                    text: "hello world".to_string(),
                    t_lag_ms: 180,
                },
            ],
            final_text: "hello world.".to_string(),
            no_speech_probability: Some(0.05),
        };

        let events = transcript_events(id, &transcript, 0.8).unwrap();

        assert_eq!(
            events,
            vec![
                SessionEvent::Partial {
                    id,
                    text: "hello".to_string(),
                    t_lag_ms: 120,
                },
                SessionEvent::Partial {
                    id,
                    text: "hello world".to_string(),
                    t_lag_ms: 180,
                },
                SessionEvent::RawFinal {
                    id,
                    text: "hello world.".to_string(),
                },
            ]
        );
    }

    #[test]
    fn request_constructor_preserves_audio_boundary_metadata() {
        let id = session_id();
        let request = AsrRequest::new(id, 16_000, 4_000, vec![0.1, -0.1], vec!["IDC".into()]);

        assert_eq!(request.id, id);
        assert_eq!(request.sample_rate, 16_000);
        assert_eq!(request.start_sample, 4_000);
        assert_eq!(request.samples, vec![0.1, -0.1]);
        assert_eq!(request.dictionary_hints, vec!["IDC"]);
    }

    #[test]
    fn fallback_chain_uses_local_cpu_after_cloud_timeout_and_gpu_unavailable() {
        let id = session_id();
        let mut stack = EngineStack::new(vec![
            ScriptedEngine::boxed(
                EngineLane::ByokCloud,
                Err(AsrError::Timeout { after_ms: 2_000 }),
            ),
            ScriptedEngine::boxed(
                EngineLane::LocalGpu,
                Err(AsrError::Unavailable("no GPU provider".to_string())),
            ),
            ScriptedEngine::boxed(EngineLane::LocalCpu, Ok(AsrTranscript::raw("local result"))),
        ]);

        let run = stack.transcribe(&request(id)).unwrap();

        assert_eq!(run.lane, EngineLane::LocalCpu);
        assert_eq!(run.attempts.len(), 3);
        assert!(matches!(
            run.attempts[0].outcome,
            EngineAttemptOutcome::Failed(AsrError::Timeout { after_ms: 2_000 })
        ));
        assert_eq!(
            run.events,
            vec![SessionEvent::RawFinal {
                id,
                text: "local result".to_string()
            }]
        );
    }

    #[test]
    fn warmup_stops_after_the_first_viable_engine() {
        let primary_calls = Arc::new(Mutex::new(0));
        let fallback_calls = Arc::new(Mutex::new(0));
        let mut stack = EngineStack::new(vec![
            WarmupEngine::boxed(
                EngineLane::LocalGpu,
                Ok(AsrWarmup::Ready),
                Arc::clone(&primary_calls),
            ),
            WarmupEngine::boxed(
                EngineLane::LocalCpu,
                Ok(AsrWarmup::Ready),
                Arc::clone(&fallback_calls),
            ),
        ]);

        let lane = stack.warm_up().unwrap();

        assert_eq!(lane, Some(EngineLane::LocalGpu));
        assert_eq!(*primary_calls.lock().unwrap(), 1);
        assert_eq!(*fallback_calls.lock().unwrap(), 0);
    }

    #[test]
    fn warmup_uses_the_fallback_after_primary_initialization_fails() {
        let primary_calls = Arc::new(Mutex::new(0));
        let fallback_calls = Arc::new(Mutex::new(0));
        let mut stack = EngineStack::new(vec![
            WarmupEngine::boxed(
                EngineLane::LocalGpu,
                Err(AsrError::Unavailable("Metal unavailable".to_string())),
                Arc::clone(&primary_calls),
            ),
            WarmupEngine::boxed(
                EngineLane::LocalCpu,
                Ok(AsrWarmup::Ready),
                Arc::clone(&fallback_calls),
            ),
        ]);

        let lane = stack.warm_up().unwrap();

        assert_eq!(lane, Some(EngineLane::LocalCpu));
        assert_eq!(*primary_calls.lock().unwrap(), 1);
        assert_eq!(*fallback_calls.lock().unwrap(), 1);

        let run = stack.transcribe(&request(session_id())).unwrap();
        assert_eq!(run.lane, EngineLane::LocalCpu);
        assert!(matches!(
            run.attempts[0].outcome,
            EngineAttemptOutcome::Failed(AsrError::Unavailable(ref detail))
                if detail == "Metal unavailable"
        ));
    }

    #[test]
    fn warmup_reports_every_initialization_failure() {
        let mut stack = EngineStack::new(vec![
            WarmupEngine::boxed(
                EngineLane::LocalGpu,
                Err(AsrError::Unavailable("Metal unavailable".to_string())),
                Arc::new(Mutex::new(0)),
            ),
            WarmupEngine::boxed(
                EngineLane::LocalCpu,
                Err(AsrError::Inference("model rejected".to_string())),
                Arc::new(Mutex::new(0)),
            ),
        ]);

        let err = stack.warm_up().unwrap_err();

        assert_eq!(
            err,
            AsrError::AllEnginesFailed {
                failures: vec![
                    "local_gpu: engine unavailable: Metal unavailable".to_string(),
                    "local_cpu: engine inference failed: model rejected".to_string(),
                ],
            }
        );
    }

    #[test]
    fn no_speech_probability_rejects_final() {
        let transcript = AsrTranscript {
            partials: Vec::new(),
            final_text: "random hallucination".to_string(),
            no_speech_probability: Some(0.92),
        };

        let err = transcript_events(session_id(), &transcript, 0.8).unwrap_err();

        assert!(matches!(
            err,
            AsrError::NoSpeech {
                probability,
                threshold: 0.8
            } if (probability - 0.92).abs() < f32::EPSILON
        ));
    }

    #[test]
    fn empty_transcript_is_rejected() {
        let err = transcript_events(session_id(), &AsrTranscript::raw("  "), 0.8).unwrap_err();

        assert_eq!(err, AsrError::EmptyTranscript);
    }

    #[test]
    fn all_engines_failed_reports_terminal_failure() {
        let id = session_id();
        let mut stack = EngineStack::new(vec![ScriptedEngine::boxed(
            EngineLane::LocalCpu,
            Err(AsrError::Inference("model missing".to_string())),
        )]);

        let err = stack.transcribe(&request(id)).unwrap_err();

        assert_eq!(
            err,
            AsrError::AllEnginesFailed {
                failures: vec!["local_cpu: engine inference failed: model missing".to_string()]
            }
        );
        assert_eq!(
            err.to_string(),
            "all configured ASR engines failed: local_cpu: engine inference failed: model missing"
        );
    }

    #[test]
    fn pending_local_asr_reports_selected_model_without_fake_output() {
        let id = session_id();
        let mut stack = pending_local_asr_stack(EngineLane::LocalCpu, Some("fixture-asr"));

        let err = stack.transcribe(&request(id)).unwrap_err();

        assert_eq!(
            err.to_string(),
            "all configured ASR engines failed: local_cpu: engine unavailable: local ASR adapter is not loaded yet for selected model 'fixture-asr'"
        );
    }

    // With `asr-onnx` compiled, a verified onnxruntime artifact routes to the real
    // OnnxCtcEngine (ADR-0016), so the "not implemented yet" boundary no longer
    // applies. This test asserts the honest pending boundary of the DEFAULT build.
    #[cfg(not(feature = "asr-onnx"))]
    #[test]
    fn artifact_aware_local_asr_reports_verified_adapter_boundary_without_fake_output() {
        let id = session_id();
        let mut stack = local_asr_stack(LocalAsrAdapterState::VerifiedArtifact {
            spec: LocalAsrAdapterSpec {
                model_id: "fixture-asr".to_string(),
                lane: EngineLane::LocalCpu,
                runtime: "onnxruntime".to_string(),
                artifact_path: PathBuf::from("/tmp/kaydence-models/fixture-asr.onnx"),
                artifact_size_bytes: 1_024,
            },
        });

        let err = stack.transcribe(&request(id)).unwrap_err();

        assert_eq!(
            err.to_string(),
            "all configured ASR engines failed: local_cpu: engine unavailable: verified onnxruntime ASR artifact for selected model 'fixture-asr' is ready at /tmp/kaydence-models/fixture-asr.onnx (1024 bytes), but the runtime adapter is not implemented yet"
        );
    }

    struct MockResidentEngine {
        lane: EngineLane,
        artifact_size_bytes: u64,
        policy: IdleResidencyPolicy,
        ctx_loaded: bool,
        state_loaded: bool,
        last_active_at: Option<Instant>,
        clock_anchor: Instant,
    }

    impl MockResidentEngine {
        fn new(lane: EngineLane, artifact_size_bytes: u64, clock_anchor: Instant) -> Self {
            Self {
                lane,
                artifact_size_bytes,
                policy: IdleResidencyPolicy::for_artifact_size(artifact_size_bytes),
                ctx_loaded: false,
                state_loaded: false,
                last_active_at: None,
                clock_anchor,
            }
        }
    }

    impl AsrEngine for MockResidentEngine {
        fn lane(&self) -> EngineLane {
            self.lane
        }

        fn warm_up(&mut self) -> Result<AsrWarmup, AsrError> {
            self.ctx_loaded = true;
            self.state_loaded = true;
            self.last_active_at = Some(self.clock_anchor);
            Ok(AsrWarmup::Ready)
        }

        fn transcribe(&mut self, _request: &AsrRequest) -> Result<AsrTranscript, AsrError> {
            self.ctx_loaded = true;
            self.state_loaded = true;
            self.last_active_at = Some(self.clock_anchor);
            Ok(AsrTranscript::raw("resident pass ok"))
        }

        fn evict_if_idle(&mut self, now: Instant) -> bool {
            if !self.policy.should_evict_state(self.last_active_at, now) {
                return false;
            }
            self.evict_idle_state()
        }

        fn evict_idle_state(&mut self) -> bool {
            let mut evicted = false;
            if self.state_loaded {
                self.state_loaded = false;
                evicted = true;
            }
            if self.policy.should_evict_context(self.artifact_size_bytes) && self.ctx_loaded {
                self.ctx_loaded = false;
                evicted = true;
            }
            if evicted {
                self.last_active_at = None;
            }
            evicted
        }
    }

    #[test]
    fn idle_residency_policy_retains_base_model_weights_and_evicts_state_after_90s() {
        let base_bytes = 59_700_000; // base.en-q5_1 (~59.7 MB)
        let policy = IdleResidencyPolicy::for_artifact_size(base_bytes);
        let t0 = Instant::now();

        assert_eq!(policy.state_idle_ttl, Some(DEFAULT_IDLE_STATE_TTL));
        assert!(!policy.should_evict_context(base_bytes));
        assert!(!policy.should_evict_state(None, t0 + Duration::from_secs(300)));
        assert!(!policy.should_evict_state(Some(t0), t0 + Duration::from_secs(89)));
        assert!(policy.should_evict_state(Some(t0), t0 + Duration::from_secs(90)));
    }

    #[test]
    fn idle_residency_policy_evicts_large_v3_turbo_context_and_state_after_30s() {
        let turbo_bytes = 573_400_000; // large-v3-turbo-q5_0 (~573.4 MB)
        let policy = IdleResidencyPolicy::for_artifact_size(turbo_bytes);
        let t0 = Instant::now();

        assert_eq!(policy.state_idle_ttl, Some(OVERSIZED_MODEL_IDLE_TTL));
        assert!(policy.should_evict_context(turbo_bytes));
        assert!(!policy.should_evict_state(Some(t0), t0 + Duration::from_secs(29)));
        assert!(policy.should_evict_state(Some(t0), t0 + Duration::from_secs(30)));
    }

    #[test]
    fn engine_stack_evicts_idle_state_and_transparently_recovers_on_next_dictation() {
        let t0 = Instant::now();
        let mut stack = EngineStack::new(vec![Box::new(MockResidentEngine::new(
            EngineLane::LocalCpu,
            573_400_000,
            t0,
        ))]);

        assert_eq!(stack.warm_up().unwrap(), Some(EngineLane::LocalCpu));
        // Burst within 30s TTL keeps resident buffers hot.
        assert_eq!(stack.evict_if_idle(t0 + Duration::from_secs(15)), 0);
        // Past 30s TTL releases resident buffers.
        assert_eq!(stack.evict_if_idle(t0 + Duration::from_secs(31)), 1);
        // Second sweep while already evicted is a no-op.
        assert_eq!(stack.evict_if_idle(t0 + Duration::from_secs(60)), 0);

        // Next dictation lazily reloads and succeeds cleanly.
        let run = stack.transcribe(&request(session_id())).unwrap();
        assert_eq!(run.transcript.final_text, "resident pass ok");
        assert_eq!(stack.evict_idle_state(), 1);
    }

    #[cfg(feature = "asr-whisper")]
    fn verified_whisper_spec(lane: EngineLane) -> LocalAsrAdapterSpec {
        LocalAsrAdapterSpec {
            model_id: "whisper-fixture".to_string(),
            lane,
            runtime: "whisper.cpp".to_string(),
            artifact_path: PathBuf::from("/tmp/kaydence-models/whisper-fixture.bin"),
            artifact_size_bytes: 147_000_000,
        }
    }

    #[cfg(feature = "asr-whisper")]
    #[test]
    fn whisper_plan_uses_cpu_when_no_acceleration_backend_is_compiled() {
        let specs = whisper_adapter_specs(&verified_whisper_spec(EngineLane::LocalGpu), false);
        let lanes = specs.iter().map(|spec| spec.lane).collect::<Vec<_>>();

        assert_eq!(lanes, vec![EngineLane::LocalCpu]);
    }

    #[cfg(feature = "asr-whisper")]
    #[test]
    fn whisper_plan_uses_gpu_then_cpu_when_acceleration_is_compiled() {
        let specs = whisper_adapter_specs(&verified_whisper_spec(EngineLane::LocalGpu), true);
        let lanes = specs.iter().map(|spec| spec.lane).collect::<Vec<_>>();

        assert_eq!(lanes, vec![EngineLane::LocalGpu, EngineLane::LocalCpu]);
    }
}
