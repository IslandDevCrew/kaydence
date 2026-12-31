//! P0-2 / P1-1 offline fixture probe. Prints transcripts to stdout, so only use
//! non-sensitive test fixtures. Never starts a microphone, UI or injector.
//! Usage: speech_eval <model-id> <weights> <sha256> <cpu|gpu> <16k-mono.s16le>...
use kaydence_lib::{
    audio::{wal, CaptureSessionSummary},
    engine::{
        local_asr_stack, AsrEngine, AsrError, AsrRequest, AsrTranscript, EngineLane, EngineStack,
        LocalAsrAdapterSpec, LocalAsrAdapterState,
    },
    events::{CleanupDial, SessionEvent, SessionId, Stage},
    pipeline::{committed_text, dictation_pipeline},
};
use sha2::{Digest, Sha256};
use std::{
    env, fs, io,
    path::{Path, PathBuf},
    time::Instant,
};
use ulid::Ulid;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

// Refuse a silent change of lane during a measurement.
struct Pinned(EngineStack, EngineLane);
impl AsrEngine for Pinned {
    fn lane(&self) -> EngineLane {
        self.1
    }
    fn transcribe(&mut self, request: &AsrRequest) -> std::result::Result<AsrTranscript, AsrError> {
        let run = self.0.transcribe(request)?;
        if self.1 != run.lane {
            return Err(AsrError::Inference("unexpected fallback".into()));
        }
        Ok(run.transcript)
    }
}

// Clean only our temporary fixture, including on inference failure.
struct Scratch(PathBuf);
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn load_fixture(path: &Path, scratch: &Scratch) -> Result<CaptureSessionSummary> {
    let bytes = fs::read(path)?;
    if bytes.is_empty() || bytes.len() % 2 != 0 {
        return Err("expected non-empty 16 kHz mono PCM16LE fixture".into());
    }
    let id = SessionId::new(Ulid::new());
    let samples: Vec<_> = bytes
        .chunks_exact(2)
        .map(|b| i16::from_le_bytes([b[0], b[1]]) as f32 / i16::MAX as f32)
        .collect();
    let mut writer = wal::WalWriter::create(&scratch.0, &id.0.to_string())?;
    writer.append(&samples)?;
    Ok(CaptureSessionSummary {
        id,
        wal_path: writer.finalize()?,
        samples_written: samples.len() as u64,
        dropped_input_samples: 0,
        started_ms: 0,
        finalized_ms: samples.len() as u64 * 1_000 / u64::from(wal::SAMPLE_RATE),
    })
}

fn main() -> Result<()> {
    let mut args = env::args().skip(1);
    let model_id = args.next().ok_or("missing model id")?;
    let artifact_path = PathBuf::from(args.next().ok_or("missing model file")?);
    let expected = args.next().ok_or("missing sha256")?;
    let lane = match args.next().as_deref() {
        Some("gpu") => EngineLane::LocalGpu,
        Some("cpu") => EngineLane::LocalCpu,
        _ => return Err("expected cpu or gpu".into()),
    };
    if args.len() == 0 {
        return Err("missing PCM fixture".into());
    }
    let mut hash = Sha256::new();
    let artifact_size_bytes = io::copy(&mut fs::File::open(&artifact_path)?, &mut hash)?;
    if format!("{:x}", hash.finalize()) != expected {
        return Err("model digest mismatch".into());
    }
    let spec = LocalAsrAdapterSpec {
        model_id,
        lane,
        runtime: "whisper.cpp".into(),
        artifact_path,
        artifact_size_bytes,
    };
    let mut stack = local_asr_stack(LocalAsrAdapterState::VerifiedArtifact { spec });
    let warm = Instant::now();
    if stack.warm_up()? != Some(lane) {
        return Err("requested lane unavailable".into());
    }
    let warmup_ms = warm.elapsed().as_secs_f64() * 1000.;
    let pinned = EngineStack::new(vec![Box::new(Pinned(stack, lane))]);
    let mut pipeline = dictation_pipeline(pinned).with_cleanup_dial(CleanupDial::Raw);
    for arg in args {
        let path = Path::new(&arg);
        let scratch = Scratch(env::temp_dir().join(format!("speech-eval-{}", Ulid::new())));
        fs::create_dir(&scratch.0)?;
        let summary = load_fixture(path, &scratch)?;
        let started = Instant::now();
        let events = pipeline.process_capture(&summary)?;
        let decode_us = started.elapsed().as_micros();
        let text = committed_text(&events).map(|c| c.text).unwrap_or_default();
        let failures = events
            .iter()
            .filter(|e| matches!(e, SessionEvent::Failed { .. }))
            .count();
        let vad_failures = events
            .iter()
            .filter(|e| {
                matches!(
                    e,
                    SessionEvent::Failed {
                        stage: Stage::Vad,
                        ..
                    }
                )
            })
            .count();
        let passes = events
            .iter()
            .filter(|e| matches!(e, SessionEvent::RawFinal { .. }))
            .count();
        println!(
            "{}",
            serde_json::json!({"clip": path.file_stem().and_then(|v| v.to_str()), "samples":summary.samples_written,
            "lane": format!("{lane:?}"), "warmupMs":warmup_ms, "decodeUs":decode_us,
            "text":text, "rawFinals":passes, "failures":failures, "vadFailures":vad_failures })
        );
    }
    Ok(())
}
