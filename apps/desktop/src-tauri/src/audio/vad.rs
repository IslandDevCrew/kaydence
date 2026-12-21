//! Speech gating at the audio/engine boundary.
//!
//! The production detector will be Silero-backed, but this module keeps the
//! contract dependency-free: WAL receives every sample first, then this gate
//! decides which 16 kHz mono samples are eligible for ASR.

use super::wal;
use std::collections::VecDeque;

pub const DEFAULT_FRAME_SAMPLES: usize = 512;
pub const DEFAULT_PRE_ROLL_MS: u32 = 250;
pub const DEFAULT_END_SILENCE_MS: u32 = 300;

#[derive(Debug, Clone, PartialEq)]
pub struct SpeechSegment {
    pub start_sample: u64,
    pub samples: Vec<f32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpeechGateConfig {
    pub sample_rate: u32,
    pub frame_samples: usize,
    pub pre_roll_samples: usize,
    pub end_silence_samples: usize,
}

impl Default for SpeechGateConfig {
    fn default() -> Self {
        Self::from_millis(
            wal::SAMPLE_RATE,
            DEFAULT_FRAME_SAMPLES,
            DEFAULT_PRE_ROLL_MS,
            DEFAULT_END_SILENCE_MS,
        )
    }
}

impl SpeechGateConfig {
    pub fn from_millis(
        sample_rate: u32,
        frame_samples: usize,
        pre_roll_ms: u32,
        end_silence_ms: u32,
    ) -> Self {
        Self {
            sample_rate,
            frame_samples,
            pre_roll_samples: samples_for_ms(sample_rate, pre_roll_ms),
            end_silence_samples: samples_for_ms(sample_rate, end_silence_ms),
        }
    }
}

pub trait VadDetector {
    /// Called once on persisted PCM, never from the real-time input callback.
    fn prepare_capture(&mut self, _samples: &[f32]) {}

    /// Frame detectors can add corroboration across an entire recognition pass.
    fn accepts_pass(&self, _samples: &[f32]) -> bool {
        true
    }

    fn is_speech(&mut self, frame: &[f32]) -> bool;
}

impl<T> VadDetector for &mut T
where
    T: VadDetector + ?Sized,
{
    fn prepare_capture(&mut self, samples: &[f32]) {
        (**self).prepare_capture(samples);
    }

    fn accepts_pass(&self, samples: &[f32]) -> bool {
        (**self).accepts_pass(samples)
    }

    fn is_speech(&mut self, frame: &[f32]) -> bool {
        (**self).is_speech(frame)
    }
}

#[derive(Debug, Clone, Copy)]
pub struct EnergyVad {
    threshold_rms: f32,
}

impl EnergyVad {
    pub fn new(threshold_rms: f32) -> Self {
        Self { threshold_rms }
    }
}

impl VadDetector for EnergyVad {
    fn is_speech(&mut self, frame: &[f32]) -> bool {
        if frame.is_empty() {
            return false;
        }

        let energy = frame.iter().map(|sample| sample * sample).sum::<f32>();
        let rms = (energy / frame.len() as f32).sqrt();
        rms >= self.threshold_rms
    }
}

/// Conservative, model-free screening for 16 kHz mono PCM. This is evidence
/// of changing voiced sound, not speaker identification or a confidence score.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum SpeechPresence {
    Silence,
    Uncertain,
    Speech,
}

const QUIET_RMS: f32 = 0.0004;

/// Keep the existing frame gate for trimming, adapting only for quiet inputs.
/// A loud frame alone can never authorize a transcription.
pub struct DictationVad(EnergyVad);

impl Default for DictationVad {
    fn default() -> Self {
        Self(EnergyVad::new(0.01))
    }
}

impl VadDetector for DictationVad {
    fn prepare_capture(&mut self, samples: &[f32]) {
        let peak_rms = samples
            .chunks(DEFAULT_FRAME_SAMPLES)
            .map(|frame| (frame.iter().map(|s| s * s).sum::<f32>() / frame.len() as f32).sqrt())
            .fold(0.0, f32::max);
        self.0 = EnergyVad::new((peak_rms / 8.0).clamp(QUIET_RMS, 0.01));
    }

    fn accepts_pass(&self, samples: &[f32]) -> bool {
        speech_presence(samples) == SpeechPresence::Speech
    }

    fn is_speech(&mut self, frame: &[f32]) -> bool {
        self.0.is_speech(frame)
    }
}

struct VoicedFrame {
    rms: f32,
    corr_1ms: f32,
    corr_2ms: f32,
}

fn voiced_frame(frame: &[f32]) -> Option<VoicedFrame> {
    // Average to 4 kHz before computing periodicity. Fixed stack workspace.
    let mut signal = [0.0; DEFAULT_FRAME_SAMPLES / 4];
    for (out, group) in signal.iter_mut().zip(frame.chunks_exact(4)) {
        *out = group.iter().sum::<f32>() * 0.25;
    }
    let mean = signal.iter().sum::<f32>() / signal.len() as f32;
    for s in &mut signal {
        *s -= mean;
    }
    let rms = (signal.iter().map(|s| s * s).sum::<f32>() / signal.len() as f32).sqrt();
    if rms < QUIET_RMS {
        return None;
    }
    // Normalize the overlapping windows by both energies, so that a single
    // spike does not look like a convincing period against a quiet background.
    let correlation = |lag: usize| {
        let mut cross = 0.0;
        let mut power = 0.0;
        for (&a, &b) in signal.iter().zip(&signal[lag..]) {
            cross += a * b;
            power += a * a + b * b;
        }
        2.0 * cross / power
    };
    // Reject broadband hiss cheaply, then look for cycles around 69–444 Hz.
    if correlation(1) < 0.23 || !(9..=58).any(|lag| correlation(lag) > 0.60) {
        return None;
    }
    Some(VoicedFrame {
        rms,
        corr_1ms: correlation(4),
        corr_2ms: correlation(8),
    })
}

/// Require two voiced 32 ms frames within 160 ms of each other, changing
/// both in level and waveform shape. Stationary fan tones can be strongly
/// periodic. Preserve uncertain input for recovery instead of guessing.
pub fn speech_presence(samples: &[f32]) -> SpeechPresence {
    let mut last: Option<(usize, VoicedFrame)> = None;
    for (index, frame) in samples.chunks_exact(DEFAULT_FRAME_SAMPLES).enumerate() {
        let Some(current) = voiced_frame(frame) else {
            continue;
        };
        if let Some((previous_index, previous)) = last {
            let change = (previous.corr_1ms - current.corr_1ms).abs()
                + (previous.corr_2ms - current.corr_2ms).abs();
            if index - previous_index <= 5
                && change > 0.18
                && previous.rms.max(current.rms) > 1.18 * previous.rms.min(current.rms)
            {
                return SpeechPresence::Speech;
            }
        }
        last = Some((index, current));
    }
    if samples.iter().all(|&s| s == 0.0) {
        SpeechPresence::Silence
    } else {
        SpeechPresence::Uncertain
    }
}

/// Real Silero VAD v5 detector (ADR-0016). ONNX-gated; loads a checksum-verified
/// LOCAL model and threads the recurrent state frame-to-frame. Fits the existing
/// [`VadDetector`] contract exactly — [`SpeechGate`] still owns pre-roll,
/// end-silence, and segment assembly. [`EnergyVad`] stays the always-compiled,
/// dependency-free fallback so the default build carries no ort/ndarray.
#[cfg(feature = "vad-silero")]
pub use silero::SileroVad;

#[cfg(feature = "vad-silero")]
mod silero {
    use super::VadDetector;
    use ndarray::{Array1, Array2, Array3};
    use ort::session::Session;
    use ort::value::Tensor;
    use std::path::Path;

    /// Silero v5 requires exactly 512 samples per frame at 16 kHz.
    const FRAME: usize = 512;
    const STATE_DIM: usize = 128;
    /// Default speech probability threshold (Silero's recommended operating point).
    pub const DEFAULT_THRESHOLD: f32 = 0.5;

    pub struct SileroVad {
        session: Session,
        state: Array3<f32>,
        sample_rate: i64,
        threshold: f32,
    }

    impl SileroVad {
        /// Load from a registry-verified local model file (never `include_bytes!` —
        /// that would bypass the sha256 gate).
        pub fn from_model_path(path: &Path, threshold: f32) -> Result<Self, String> {
            let session = Session::builder()
                .and_then(|mut b| b.commit_from_file(path))
                .map_err(|e| format!("silero load {}: {e}", path.display()))?;
            Ok(Self {
                session,
                state: Array3::zeros((2, 1, STATE_DIM)),
                sample_rate: 16_000,
                threshold,
            })
        }

        /// Re-zero the recurrent state at the start of each independent stream —
        /// reusing state across streams corrupts early-frame decisions.
        pub fn reset(&mut self) {
            self.state.fill(0.0);
        }

        fn probability(&mut self, frame: &[f32]) -> Result<f32, String> {
            // Zero-pad/truncate to the fixed 512-sample window (also handles the
            // partial final frame the SpeechGate flush emits).
            let mut buf = vec![0f32; FRAME];
            let n = frame.len().min(FRAME);
            buf[..n].copy_from_slice(&frame[..n]);

            let input = Array2::from_shape_vec((1, FRAME), buf).map_err(|e| e.to_string())?;
            let sr = Array1::from_elem(1, self.sample_rate);

            let outputs = self
                .session
                .run(ort::inputs![
                    "input" => Tensor::from_array(input).map_err(|e| e.to_string())?,
                    "state" => Tensor::from_array(self.state.clone()).map_err(|e| e.to_string())?,
                    "sr" => Tensor::from_array(sr).map_err(|e| e.to_string())?,
                ])
                .map_err(|e| e.to_string())?;

            let (_, prob) = outputs["output"]
                .try_extract_tensor::<f32>()
                .map_err(|e| e.to_string())?;
            let p = prob.first().copied().unwrap_or(0.0);

            let (shape, new_state) = outputs["stateN"]
                .try_extract_tensor::<f32>()
                .map_err(|e| e.to_string())?;
            self.state = Array3::from_shape_vec(
                (shape[0] as usize, shape[1] as usize, shape[2] as usize),
                new_state.to_vec(),
            )
            .map_err(|e| e.to_string())?;
            Ok(p)
        }
    }

    impl VadDetector for SileroVad {
        fn is_speech(&mut self, frame: &[f32]) -> bool {
            if frame.is_empty() {
                return false;
            }
            // Fail-safe: on any inference error, report NO speech (never fabricate
            // a segment). The WAL already holds every sample (non-negotiable #2).
            self.probability(frame)
                .map(|p| p >= self.threshold)
                .unwrap_or(false)
        }
    }
}

pub struct SpeechGate<D> {
    detector: D,
    config: SpeechGateConfig,
    frame_buffer: Vec<f32>,
    pre_roll: VecDeque<f32>,
    active: Option<ActiveSegment>,
    pending_silence: Vec<f32>,
    next_frame_start_sample: u64,
}

impl<D> SpeechGate<D>
where
    D: VadDetector,
{
    pub fn new(detector: D, config: SpeechGateConfig) -> Self {
        assert!(config.frame_samples > 0, "frame_samples must be non-zero");
        Self {
            detector,
            config,
            frame_buffer: Vec::with_capacity(config.frame_samples),
            pre_roll: VecDeque::with_capacity(config.pre_roll_samples),
            active: None,
            pending_silence: Vec::new(),
            next_frame_start_sample: 0,
        }
    }

    pub fn push_samples(&mut self, samples: &[f32]) -> Vec<SpeechSegment> {
        let mut segments = Vec::new();
        self.frame_buffer.extend_from_slice(samples);

        while self.frame_buffer.len() >= self.config.frame_samples {
            let frame = self
                .frame_buffer
                .drain(..self.config.frame_samples)
                .collect::<Vec<_>>();
            let is_speech = self.detector.is_speech(&frame);
            self.process_frame(&frame, is_speech, &mut segments);
            self.next_frame_start_sample += frame.len() as u64;
        }

        segments
    }

    pub fn flush(&mut self) -> Option<SpeechSegment> {
        if !self.frame_buffer.is_empty() {
            let frame = std::mem::take(&mut self.frame_buffer);
            let is_speech = self.detector.is_speech(&frame);
            let mut segments = Vec::new();
            self.process_frame(&frame, is_speech, &mut segments);
            self.next_frame_start_sample += frame.len() as u64;
            // A short final frame may cross the end-of-speech threshold.
            if let Some(completed) = segments.pop() {
                return Some(completed);
            }
        }

        self.pending_silence.clear();
        self.active.take().map(|active| SpeechSegment {
            start_sample: active.start_sample,
            samples: active.samples,
        })
    }

    fn process_frame(&mut self, frame: &[f32], is_speech: bool, segments: &mut Vec<SpeechSegment>) {
        match (&mut self.active, is_speech) {
            (None, false) => self.push_pre_roll(frame),
            (None, true) => self.start_segment_with_pre_roll(frame),
            (Some(active), true) => {
                active.samples.append(&mut self.pending_silence);
                active.samples.extend_from_slice(frame);
            }
            (Some(_), false) => {
                self.pending_silence.extend_from_slice(frame);
                if self.pending_silence.len() >= self.config.end_silence_samples {
                    if let Some(active) = self.active.take() {
                        segments.push(SpeechSegment {
                            start_sample: active.start_sample,
                            samples: active.samples,
                        });
                    }
                    let silence = std::mem::take(&mut self.pending_silence);
                    self.push_pre_roll(&silence);
                }
            }
        }
    }

    fn start_segment_with_pre_roll(&mut self, frame: &[f32]) {
        let pre_roll_len = self.pre_roll.len();
        let start_sample = self
            .next_frame_start_sample
            .saturating_sub(pre_roll_len as u64);
        let mut samples = Vec::with_capacity(pre_roll_len + frame.len());
        samples.extend(self.pre_roll.drain(..));
        samples.extend_from_slice(frame);
        self.active = Some(ActiveSegment {
            start_sample,
            samples,
        });
    }

    fn push_pre_roll(&mut self, samples: &[f32]) {
        if self.config.pre_roll_samples == 0 {
            self.pre_roll.clear();
            return;
        }

        for sample in samples {
            if self.pre_roll.len() == self.config.pre_roll_samples {
                self.pre_roll.pop_front();
            }
            self.pre_roll.push_back(*sample);
        }
    }
}

struct ActiveSegment {
    start_sample: u64,
    samples: Vec<f32>,
}

fn samples_for_ms(sample_rate: u32, ms: u32) -> usize {
    (((sample_rate as u64) * (ms as u64)) / 1_000) as usize
}

#[cfg(test)]
pub(crate) fn test_voiced_samples(length: usize, amplitude: f32) -> Vec<f32> {
    // Two distinct periodic sounds, for testing the gate without ASR weights.
    (0..length)
        .map(|i| {
            let (hz, level) = if i < 2 * DEFAULT_FRAME_SAMPLES {
                (125.0, amplitude)
            } else {
                (250.0, amplitude / 2.0)
            };
            level * (std::f32::consts::TAU * hz * i as f32 / wal::SAMPLE_RATE as f32).sin()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speech_presence_rejects_silence_dc_clicks_hiss_and_fan_tones() {
        use SpeechPresence::{Silence, Uncertain};
        assert_eq!(speech_presence(&[]), Silence);
        let mut samples = vec![0.0; 16_000];
        assert_eq!(speech_presence(&samples), Silence);
        samples[42] = 0.8;
        assert_eq!(speech_presence(&samples), Uncertain);
        samples.fill(0.08);
        assert_eq!(speech_presence(&samples), Uncertain);
        let mut seed = 7331_u32;
        for sample in &mut samples {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            *sample = seed as i32 as f32 / i32::MAX as f32 * 0.08;
        }
        assert_eq!(speech_presence(&samples), Uncertain);
        for hz in [60.0, 120.0, 195.0, 400.0, 880.0] {
            for (i, sample) in samples.iter_mut().enumerate() {
                *sample = 0.12 * (std::f32::consts::TAU * hz * i as f32 / 16_000.0).sin();
            }
            assert_eq!(speech_presence(&samples), Uncertain);
        }
    }

    #[test]
    fn speech_presence_accepts_quiet_short_modulated_voicing() {
        for level in [0.15, 0.003] {
            let samples = test_voiced_samples(4_800, level);
            assert_eq!(speech_presence(&samples), SpeechPresence::Speech);
        }
    }

    fn test_config() -> SpeechGateConfig {
        SpeechGateConfig {
            sample_rate: 1_000,
            frame_samples: 2,
            pre_roll_samples: 4,
            end_silence_samples: 4,
        }
    }

    fn gate() -> SpeechGate<EnergyVad> {
        SpeechGate::new(EnergyVad::new(0.2), test_config())
    }

    #[test]
    fn default_config_matches_audio_boundary_and_preroll_contract() {
        let config = SpeechGateConfig::default();

        assert_eq!(config.sample_rate, wal::SAMPLE_RATE);
        assert_eq!(config.frame_samples, DEFAULT_FRAME_SAMPLES);
        assert_eq!(config.pre_roll_samples, 4_000);
        assert_eq!(config.end_silence_samples, 4_800);
    }

    #[test]
    fn energy_vad_detects_frames_above_threshold() {
        let mut vad = EnergyVad::new(0.2);

        assert!(!vad.is_speech(&[0.01, -0.01, 0.0, 0.02]));
        assert!(vad.is_speech(&[0.25, -0.25, 0.3, -0.3]));
    }

    #[test]
    fn speech_segment_includes_configured_pre_roll() {
        let mut gate = gate();

        assert!(gate.push_samples(&[0.0, 0.0, 0.0, 0.0]).is_empty());
        assert!(gate.push_samples(&[0.5, 0.5]).is_empty());
        let segment = gate.flush().unwrap();

        assert_eq!(segment.start_sample, 0);
        assert_eq!(segment.samples, vec![0.0, 0.0, 0.0, 0.0, 0.5, 0.5]);
    }

    #[test]
    fn long_leading_silence_is_trimmed_to_pre_roll() {
        let mut gate = gate();

        assert!(gate
            .push_samples(&[0.0, 0.0, 0.0, 0.0, 0.0, 0.0])
            .is_empty());
        assert!(gate.push_samples(&[0.5, 0.5]).is_empty());
        let segment = gate.flush().unwrap();

        assert_eq!(segment.start_sample, 2);
        assert_eq!(segment.samples, vec![0.0, 0.0, 0.0, 0.0, 0.5, 0.5]);
    }

    #[test]
    fn short_pause_stays_inside_active_segment() {
        let mut gate = gate();

        assert!(gate.push_samples(&[0.5, 0.5]).is_empty());
        assert!(gate.push_samples(&[0.0, 0.0]).is_empty());
        assert!(gate.push_samples(&[0.6, 0.6]).is_empty());
        let segment = gate.flush().unwrap();

        assert_eq!(segment.start_sample, 0);
        assert_eq!(segment.samples, vec![0.5, 0.5, 0.0, 0.0, 0.6, 0.6]);
    }

    #[test]
    fn configured_silence_ends_segment_without_trailing_silence() {
        let mut gate = gate();

        assert!(gate.push_samples(&[0.5, 0.5]).is_empty());
        let ended = gate.push_samples(&[0.0, 0.0, 0.0, 0.0]);
        assert_eq!(ended.len(), 1);
        assert_eq!(ended[0].samples, vec![0.5, 0.5]);

        assert!(gate.push_samples(&[0.4, 0.4]).is_empty());
        let next = gate.flush().unwrap();
        assert_eq!(next.start_sample, 2);
        assert_eq!(next.samples, vec![0.0, 0.0, 0.0, 0.0, 0.4, 0.4]);
    }

    #[test]
    fn incomplete_frames_are_buffered_until_flush() {
        let mut gate = gate();

        assert!(gate.push_samples(&[0.5]).is_empty());
        let segment = gate.flush().unwrap();

        assert_eq!(segment.start_sample, 0);
        assert_eq!(segment.samples, vec![0.5]);
    }
}
