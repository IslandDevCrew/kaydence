//! P1-1a. An opt-in, revisable view of the latest ten seconds. A worker
//! owns its own CPU decoder only during capture. No callback, history,
//! injection, cleanup or final-pass engine ever receives these drafts.

use crate::{
    audio::{
        vad::{speech_presence, SpeechPresence},
        wal,
    },
    engine::{self, AsrRequest, EngineLane, LocalAsrAdapterSpec, LocalAsrAdapterState},
    events::{SessionEvent, SessionId},
    focus_target,
    inject::{self, FieldKind, FocusTarget, TextInjector},
    models,
    profiles::{self, ResolveSessionTarget, SessionTarget},
    settings::FirstRunAsrRuntimeStatus,
    CapsuleStateSnapshot, CapsuleStateStore, MAIN_WINDOW_LABEL, SESSION_STATE_EVENT,
};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tauri::{Emitter, Manager};

const MODEL: &str = "whisper-base-en-q5_1";
const INTERVAL: Duration = Duration::from_millis(180);

pub(super) fn supported(status: &FirstRunAsrRuntimeStatus) -> bool {
    cfg!(feature = "asr-whisper")
        && status.adapter_ready
        && status.selected_model_id.as_deref() == Some(MODEL)
        && status.runtime.as_deref() == Some("whisper.cpp")
        && matches!(status.lane.as_deref(), Some("gpu" | "cpu"))
}

#[derive(Debug)]
struct Request {
    id: SessionId,
    bound: FocusTarget,
    window: inject::CaptureWindow,
    wal: PathBuf,
}

#[derive(Default, Debug)]
struct Grant {
    enabled: bool,
    active: Option<SessionId>,
    pending: Option<Request>,
    // A revoked preview must not revoke a secure verdict for this capture.
    secure_session: Option<SessionId>,
    protection_failed: Option<SessionId>,
}

#[derive(Default, Debug)]
pub(super) struct Preview {
    grant: Mutex<Grant>,
    // A slow decoder can cost the next capture its preview, never queue one.
    worker: Mutex<()>,
}

impl Preview {
    pub(super) fn set_enabled(&self, enabled: bool) -> bool {
        let Ok(mut grant) = self.grant.lock() else {
            return false;
        };
        if !enabled {
            grant.active = None;
            grant.pending = None;
        }
        grant.enabled = enabled;
        enabled
    }

    pub(super) fn stop(&self) -> (Option<SessionId>, bool) {
        let mut grant = self.grant.lock().unwrap_or_else(|e| e.into_inner());
        grant.active = None;
        grant.pending = None;
        (
            grant.secure_session.take(),
            grant.protection_failed.take().is_some(),
        )
    }

    // Capture and preview share the start verdict, including when drafts
    // are disabled. Only an explicitly editable field can receive drafts.
    pub(super) fn arm(
        &self,
        id: SessionId,
        target: &SessionTarget,
        window: &inject::CaptureWindow,
        dir: &Path,
        injector: &dyn TextInjector,
    ) -> FieldKind {
        let field = injector.focused_field();
        let bound = focus_target(target);
        if !window.observe() || !bound.verified || field != FieldKind::Editable {
            return field;
        }
        if let Ok(mut grant) = self.grant.lock() {
            if grant.enabled {
                grant.active = Some(id);
                grant.pending = Some(Request {
                    id,
                    bound,
                    window: window.clone(),
                    wal: dir.join(format!("{}.wav", id.0)),
                });
            }
        }
        field
    }

    fn editable(&self, job: &Request, inspector: &dyn TextInjector) -> bool {
        // Serialize the actual field observation with stop. Never wait for
        // the worker's decoder or audio read on the release path.
        let Ok(mut grant) = self.grant.lock() else {
            return false;
        };
        if grant.active != Some(job.id) {
            return false;
        }
        let field = inspector.focused_field();
        if field == FieldKind::Secure {
            grant.secure_session = Some(job.id);
            if !job
                .wal
                .parent()
                .is_some_and(|dir| super::protect_active_recording(dir, job.id))
            {
                grant.protection_failed = Some(job.id);
                grant.active = None;
            }
        }
        job.window.observe() && field == FieldKind::Editable
    }

    fn active(&self, id: SessionId) -> bool {
        self.grant.lock().is_ok_and(|g| g.active == Some(id))
    }

    #[cfg(test)]
    pub(super) fn run_pending_until_refusal(
        &self,
        resolver: &mut dyn ResolveSessionTarget,
        inspector: &dyn TextInjector,
    ) {
        let job = self.grant.lock().unwrap().pending.take().unwrap();
        run(
            self,
            job,
            &mut engine::EngineStack::empty(),
            resolver,
            inspector,
            |draft| assert!(draft.text.is_none()),
        );
    }

    // Serialize only the final eligibility check and publication with stop.
    // Do not put a partial in the replayable capsule snapshot.
    fn publish(&self, id: SessionId, emit: impl FnOnce()) {
        if let Ok(grant) = self.grant.lock() {
            if grant.active == Some(id) {
                emit();
            }
        }
    }
}

pub(super) fn launch<R: tauri::Runtime>(app: &tauri::AppHandle<R>, snap: &CapsuleStateSnapshot) {
    let store = Arc::clone(&*app.state::<Arc<CapsuleStateStore>>());
    let Ok(mut grant) = store.preview.grant.lock() else {
        return;
    };
    let Some(job) = grant.pending.as_ref() else {
        return;
    };
    if snap.utterance_id.as_deref() != Some(&job.id.0.to_string()) {
        return;
    }
    let Some(job) = grant.pending.take() else {
        return;
    };
    drop(grant);
    let app = app.clone();
    let _ = std::thread::Builder::new()
        .name("speech-draft".into())
        .spawn(move || {
            let preview = &store.preview;
            let Ok(_exclusive) = preview.worker.try_lock() else {
                return;
            };
            if !preview.active(job.id) {
                return;
            }
            let Ok(dir) = app.path().app_data_dir() else {
                return;
            };
            let Some(mut decoder) = local_decoder(&dir.join("models")) else {
                return;
            };
            let mut resolver = profiles::platform_target_resolver();
            let inspector = inject::platform_injector();
            let id = job.id;
            run(
                preview,
                job,
                &mut decoder,
                &mut resolver,
                &inspector,
                |draft| {
                    let _ = app.emit_to(MAIN_WINDOW_LABEL, SESSION_STATE_EVENT, draft);
                },
            );
            // Do not acquire the runtime while holding the preview grant.
            // stop() on the release path performs the same protection check.
            if preview
                .grant
                .lock()
                .is_ok_and(|g| g.protection_failed == Some(id))
            {
                let runtime = app
                    .state::<super::HotkeyRuntimeHandle>()
                    .inner
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                if let Some(runtime) = runtime {
                    let aborted = runtime
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .abort_private_capture(id);
                    if aborted {
                        super::emit_capsule_state(&app, &store.snapshot(super::any_unix_ms()));
                    }
                }
            }
        });
}

/// Recheck the pinned bytes on the worker before loading. A singleton CPU
/// stack excludes fallback, remote lanes and the final decoder's GPU context.
fn local_decoder(models_dir: &Path) -> Option<engine::EngineStack> {
    let registry = models::ModelRegistry::embedded().ok()?;
    let model = registry.require(MODEL).ok()?;
    let path = model.artifact_path(models_dir).ok()?;
    let size = path.metadata().ok()?.len();
    if model.runtime != "whisper.cpp"
        || size > engine::DEFAULT_RESIDENT_MODEL_CAP_BYTES
        || models::hash_file_sha256(&path).ok()? != model.sha256
    {
        return None;
    }
    let spec = LocalAsrAdapterSpec {
        model_id: MODEL.into(),
        runtime: model.runtime.clone(),
        artifact_size_bytes: size,
        artifact_path: path,
        lane: EngineLane::LocalCpu,
    };
    Some(engine::local_asr_stack(
        LocalAsrAdapterState::VerifiedArtifact { spec },
    ))
}

fn run(
    preview: &Preview,
    job: Request,
    decoder: &mut engine::EngineStack,
    resolver: &mut dyn ResolveSessionTarget,
    inspector: &dyn TextInjector,
    mut emit: impl FnMut(&CapsuleStateSnapshot),
) {
    let mut draft = CapsuleStateSnapshot {
        state: "listening".into(),
        utterance_id: Some(job.id.0.to_string()),
        ..Default::default()
    };
    let mut seen = 0;
    let mut safe = || {
        let current = focus_target(&resolver.resolve_session_target());
        // Preserve a mismatch even if the original window returns before
        // the field probe. A password in another app is still a refusal.
        if inject::verify_focus_binding(&job.bound, &current).is_err() {
            job.window.invalidate();
        }
        preview.editable(&job, inspector)
    };
    // Checking after every read and decode makes a failed focus check final
    // for this capture, even if the user switches back to the original app.
    while preview.active(job.id) {
        let started = Instant::now();
        let Ok((total, samples)) = wal::read_live_tail(&job.wal) else {
            break;
        };
        if !safe() || !preview.active(job.id) {
            break;
        }
        if total > seen {
            let fresh = samples.len().min((total - seen) as usize);
            let recent = &samples[samples.len() - fresh..];
            let energy = recent.iter().map(|s| s * s).sum::<f32>();
            draft.rms = Some((energy / fresh as f32).sqrt());
            if samples.len() >= wal::SAMPLE_RATE as usize / 3 {
                seen = total;
                // Include a short overlap for syllables crossing reads. Old
                // speech in the ten-second context cannot qualify new noise.
                let start = samples
                    .len()
                    .saturating_sub(fresh + wal::SAMPLE_RATE as usize / 4);
                if energy > 0.0 && speech_presence(&samples[start..]) == SpeechPresence::Speech {
                    let request = AsrRequest::new(
                        job.id,
                        wal::SAMPLE_RATE,
                        total - samples.len() as u64,
                        samples,
                        vec![],
                    );
                    if let Ok(result) = decoder.transcribe(&request) {
                        draft.text =
                            result
                                .events
                                .into_iter()
                                .rev()
                                .find_map(|event| match event {
                                    SessionEvent::Partial { id, text, .. } if id == job.id => {
                                        Some(text)
                                    }
                                    _ => None,
                                });
                    }
                    if !preview.active(job.id) || !safe() {
                        break;
                    }
                }
            }
            preview.publish(job.id, || emit(&draft));
        }
        std::thread::sleep(INTERVAL.saturating_sub(started.elapsed()));
    }
    draft.text = None;
    draft.rms = None;
    preview.publish(job.id, || emit(&draft));
}

#[cfg(test)]
mod tests;
