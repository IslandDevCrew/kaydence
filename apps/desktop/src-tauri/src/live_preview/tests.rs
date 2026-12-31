use super::*;
use crate::{
    engine::{AsrEngine, AsrError, AsrTranscript, EngineStack, PartialTranscript},
    events::AppRef,
    inject::{InjectError, InjectorCaps},
    profiles::{AppProfile, TargetSource},
};
use std::fs;
use ulid::Ulid;

struct Inspector(FieldKind);
impl TextInjector for Inspector {
    fn caps(&self) -> InjectorCaps {
        panic!("must never prepare an insertion")
    }
    fn focused_field(&self) -> FieldKind {
        self.0
    }
    fn insert_native(&mut self, _: &str) -> Result<(), InjectError> {
        panic!("draft inserted")
    }
    fn synth_text(&mut self, _: &str) -> Result<(), InjectError> {
        panic!("draft typed")
    }
}

fn editor() -> SessionTarget {
    SessionTarget {
        app: AppRef {
            id: "editor".into(),
            name: "Editor".into(),
        },
        profile: AppProfile::default_profile(),
        source: TargetSource::Detected,
    }
}

/// Switch apps after a bounded number of successful focus checks.
struct Focus(usize);
impl ResolveSessionTarget for Focus {
    fn resolve_session_target(&mut self) -> SessionTarget {
        let mut target = editor();
        if self.0 == 0 {
            target.app.id = "elsewhere".into();
        } else {
            self.0 -= 1;
        }
        target
    }
}

struct Scripted;
impl AsrEngine for Scripted {
    fn lane(&self) -> EngineLane {
        EngineLane::LocalCpu
    }
    fn transcribe(&mut self, _: &AsrRequest) -> Result<AsrTranscript, AsrError> {
        Ok(AsrTranscript {
            partials: vec![PartialTranscript {
                text: "draft".into(),
                t_lag_ms: 0,
            }],
            final_text: "never project final".into(),
            no_speech_probability: None,
        })
    }
}

fn test_window() -> inject::CaptureWindow {
    inject::CaptureWindow::new(inject::WindowBinding::test_window())
}

#[test]
fn grant_refuses_unknown_apps_and_fields_and_does_not_revive_after_stop() {
    let p = Preview::default();
    let id = SessionId(Ulid::new());
    let dir = Path::new(".");
    let allowed = Inspector(FieldKind::Editable);
    p.arm(id, &editor(), &test_window(), dir, &allowed);
    assert!(!p.active(id));
    p.set_enabled(true);
    let mut unknown = editor();
    unknown.source = TargetSource::Unknown;
    p.arm(id, &unknown, &test_window(), dir, &allowed);
    assert!(!p.active(id));
    for field in [FieldKind::Secure, FieldKind::Unknown, FieldKind::NoTarget] {
        p.arm(id, &editor(), &test_window(), dir, &Inspector(field));
        assert!(!p.active(id));
    }
    p.arm(id, &editor(), &test_window(), dir, &allowed);
    assert!(p.active(id));
    p.stop();
    p.publish(id, || panic!("post-release event"));
    p.arm(
        SessionId(Ulid::new()),
        &editor(),
        &test_window(),
        dir,
        &allowed,
    );
    p.publish(id, || panic!("cross-session event"));
    p.set_enabled(false);
    p.set_enabled(true);
    assert!(p.grant.lock().unwrap().active.is_none());
}

fn replay(
    decoder: &mut EngineStack,
    chunks: &[&[f32]],
    safe_checks: usize,
) -> Vec<CapsuleStateSnapshot> {
    let id = SessionId(Ulid::new());
    let dir = std::env::temp_dir().join(format!("speech-preview-{}", id.0));
    let mut writer = wal::WalWriter::create(&dir, &id.0.to_string()).unwrap();
    let mut batches = chunks.iter();
    writer.append(batches.next().unwrap()).unwrap();
    let store = CapsuleStateStore::default();
    let inspector = Inspector(FieldKind::Editable);
    store.preview.set_enabled(true);
    store
        .preview
        .arm(id, &editor(), &test_window(), &dir, &inspector);
    let job = store.preview.grant.lock().unwrap().pending.take().unwrap();
    let mut drafts = vec![];
    run(
        &store.preview,
        job,
        decoder,
        &mut Focus(safe_checks),
        &inspector,
        |draft| {
            assert_eq!(draft.state, "listening");
            assert_eq!(draft.utterance_id, Some(id.0.to_string()));
            assert!(draft.raw_text.is_none());
            assert!(store.snapshot(0).text.is_none());
            drafts.push(draft.clone());
            if let Some(batch) = batches.next() {
                writer.append(batch).unwrap()
            }
        },
    );
    assert!(drafts.pop().unwrap().text.is_none()); // cleared on focus loss
    let path = writer.finalize().unwrap();
    let expected: usize = chunks.iter().map(|c| c.len()).sum();
    assert_eq!(wal::read_samples(&path).unwrap().samples.len(), expected);
    fs::remove_dir_all(dir).unwrap();
    drafts
}

#[test]
fn verifies_focus_after_decode_and_never_publishes_a_final() {
    let mut decoder = EngineStack::new(vec![Box::new(Scripted)]);
    let samples = &crate::audio::vad::test_voiced_samples(8000, 0.03);
    assert!(replay(&mut decoder, &[samples], 1).is_empty());
    let drafts = replay(&mut decoder, &[samples], 2);
    assert_eq!(drafts[0].text.as_deref(), Some("draft"));
    let silence = replay(&mut decoder, &[&[0.; 8000]], 1);
    assert_eq!(silence[0].rms, Some(0.0));
    assert!(silence[0].text.is_none());
}

#[test]
fn loud_uncertain_signal_shows_level_without_a_draft() {
    let mut decoder = EngineStack::new(vec![Box::new(Scripted)]);
    let frames = replay(&mut decoder, &[&[0.1; 8_000]], 1);
    assert_eq!(frames.len(), 1);
    assert!(frames[0].rms.unwrap() > 0.09);
    assert!(frames[0].text.is_none());
}

#[test]
fn wal_is_bounded_and_read_only_while_growing() {
    let dir = std::env::temp_dir().join(format!("speech-tail-{}", Ulid::new()));
    let mut writer = wal::WalWriter::create(&dir, "draft").unwrap();
    writer.append(&vec![0.5; 170_000]).unwrap();
    let before = fs::read(writer.path()).unwrap();
    let (total, audio) = wal::read_live_tail(writer.path()).unwrap();
    assert_eq!(total, 170_000);
    assert_eq!(audio.len(), 160_000);
    assert_eq!(before, fs::read(writer.path()).unwrap());
    writer.append(&[0.25]).unwrap();
    assert_eq!(wal::read_live_tail(writer.path()).unwrap().0, 170_001);
    writer.finalize().unwrap();
    fs::remove_dir_all(dir).unwrap();
}

#[cfg(feature = "asr-whisper")]
#[test]
#[ignore = "requires pinned q5 in KAYDENCE_PREVIEW_MODELS and a 16 kHz PCM16 mono canonical synthetic WAV in KAYDENCE_PREVIEW_WAV with reference in KAYDENCE_PREVIEW_EXPECT"]
fn live_preview_growing_fixture() {
    whisper_rs::install_logging_hooks(); // same privacy posture as app startup
    let models = PathBuf::from(std::env::var_os("KAYDENCE_PREVIEW_MODELS").unwrap());
    let mut decoder = local_decoder(&models).unwrap();
    let file = PathBuf::from(std::env::var_os("KAYDENCE_PREVIEW_WAV").unwrap());
    let (total, samples) = wal::read_live_tail(&file).unwrap();
    assert_eq!(
        total as usize,
        samples.len(),
        "fixture must be <=10 seconds"
    );
    let chunks = samples.chunks(8000).collect::<Vec<_>>();
    let drafts = replay(&mut decoder, &chunks, chunks.len() * 2);
    assert_eq!(drafts.len(), chunks.len());
    let counts: Vec<usize> = drafts
        .iter()
        .map(|d| {
            d.text
                .as_deref()
                .unwrap_or_default()
                .split_whitespace()
                .count()
        })
        .collect();
    assert!(counts
        .windows(2)
        .any(|pair| pair[0] > 0 && pair[1] > pair[0]));
    let expected = std::env::var("KAYDENCE_PREVIEW_EXPECT").unwrap();
    let words = |text: &str| {
        text.split_whitespace()
            .map(|word| {
                word.trim_matches(|ch: char| ch.is_ascii_punctuation())
                    .to_lowercase()
            })
            .collect::<Vec<_>>()
    };
    let last = drafts.last().unwrap().text.as_deref().unwrap();
    assert!(
        words(last) == words(&expected),
        "last hypothesis differs from the fixture words"
    );
    eprintln!(
        "{}",
        serde_json::json!({
            "model": MODEL, "lane": "cpu", "fixture_sha256": models::hash_file_sha256(&file).unwrap(),
            "wal_samples": total, "chunk_samples": 8000, "word_counts": counts,
            "focus": "scripted editable field, then app switch", "cleared_on_switch": true, "last_words_match_reference": true
        })
    );
}
