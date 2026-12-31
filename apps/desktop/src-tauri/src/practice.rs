//! Private mic checks have a dedicated capture destination, never a foreground
//! application. They share the local recognizer, not the dictation dispatcher.
use super::*;
use serde::Serialize;
use std::path::Path;

pub(super) struct Practice {
    recorder: audio::WalCaptureRuntime,
    path: PathBuf,
    token: String,
}

impl Drop for Practice {
    fn drop(&mut self) {
        if self.recorder.active_session_id().is_some() {
            let _ = self.recorder.discard_capture(current_unix_ms());
        }
        let _ = audio::wal::zeroize_and_remove_wal(&self.path);
    }
}

// Isolated from the ordinary sessions directory, including crash recovery.
pub(super) fn sweep(root: &Path) {
    let directory = root.join("practice").join("sessions");
    if [&root.join("practice"), &directory]
        .iter()
        .any(|p| p.is_symlink())
    {
        return;
    }
    if let Ok(files) = std::fs::read_dir(directory) {
        for file in files.flatten() {
            let path = file.path();
            if path.extension().is_some_and(|x| x == "wav")
                && path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .is_some_and(|s| s.parse::<ulid::Ulid>().is_ok())
                && file.file_type().is_ok_and(|kind| kind.is_file())
            {
                let _ = audio::wal::zeroize_and_remove_wal(&path);
            }
        }
    }
}

impl Practice {
    fn begin(mut recorder: audio::WalCaptureRuntime) -> Result<Self, String> {
        let id = recorder
            .start_capture(current_unix_ms())
            .map_err(|e| match e {
                audio::CaptureRuntimeError::SelectedInputUnavailable => {
                    "Selected input unavailable. Reconnect it or choose another microphone."
                }
                _ => "Could not start the microphone. Check input and permissions.",
            })?;
        let token = id.0.to_string();
        let path = recorder.sessions_dir().join(format!("{token}.wav"));
        Ok(Self {
            recorder,
            path,
            token,
        })
    }

    fn finish(
        mut self,
        processor: &mut dyn pipeline::CaptureProcessor,
    ) -> Result<PracticeResult, String> {
        let fault = self.recorder.active_mic_fault();
        let summary = self
            .recorder
            .finalize_capture(current_unix_ms())
            .map_err(|_| "Microphone stopped unexpectedly.")?;
        if fault || self.recorder.last_mic_fault() || summary.dropped_input_samples > 0 {
            return Err("Audio interrupted. Check the input and try again.".into());
        }
        processor.set_cleanup_dial(CleanupDial::Raw);
        let events = processor.process_capture(&summary);
        audio::wal::zeroize_and_remove_wal(&self.path)
            .map_err(|_| "Could not remove practice audio. Restart to retry cleanup.")?;
        let events = events.map_err(|_| "Check the local speech model and try again.")?;
        let raw = pipeline::committed_text(&events)
            .map(|commit| commit.text)
            .filter(|s| !s.trim().is_empty())
            .ok_or("No clear speech. Try a short sentence.")?;
        let light = cleanup::clean_text(&raw, CleanupDial::Light).text;
        Ok(PracticeResult { raw, light })
    }
}

#[derive(Serialize)]
pub(super) struct PracticeResult {
    raw: String,
    light: String,
}

fn runtime(handle: &HotkeyRuntimeHandle) -> Result<Arc<Mutex<HotkeyRuntime>>, String> {
    handle
        .inner
        .lock()
        .map_err(|_| "Recorder unavailable")?
        .clone()
        .ok_or_else(|| "Set up the shortcut and model first.".into())
}
fn main_only(window: &tauri::WebviewWindow) -> Result<(), String> {
    if window.label() != MAIN_WINDOW_LABEL {
        return Err("Main window required.".into());
    }
    Ok(())
}
pub(super) fn abort(handle: &HotkeyRuntimeHandle) {
    if let Ok(runtime) = runtime(handle) {
        if let Ok(mut r) = runtime.lock() {
            r.practice.take();
        }
    }
}
#[derive(Serialize)]
pub(super) struct InputMenu {
    current: Option<String>,
    choices: Vec<audio::inputs::Choice>,
}

fn require_focus(window: &tauri::WebviewWindow) -> Result<(), String> {
    main_only(window)?;
    if !window.is_focused().unwrap_or(false) {
        return Err("Return to Kaydence to choose a microphone.".into());
    }
    Ok(())
}

#[tauri::command]
pub(super) async fn microphone_inputs(
    window: tauri::WebviewWindow,
    handle: tauri::State<'_, HotkeyRuntimeHandle>,
    list: bool,
) -> Result<InputMenu, String> {
    main_only(&window)?;
    let shared = runtime(&handle)?;
    let busy = "Finish recording before choosing a microphone.";
    {
        let guard = shared.try_lock().map_err(|_| "Recorder busy.")?;
        if !list {
            return Ok(InputMenu {
                current: guard.recorder.selected_label().map(str::to_owned),
                choices: Vec::new(),
            });
        }
        if !guard.is_idle() {
            return Err(busy.into());
        }
    }
    require_focus(&window)?;
    // Drivers can stall while probing hardware. Never block the hotkey lock.
    let devices = tauri::async_runtime::spawn_blocking(audio::inputs::enumerate)
        .await
        .map_err(|_| "Could not list microphones.")??;
    require_focus(&window)?;
    let mut guard = shared.try_lock().map_err(|_| "Recorder busy.")?;
    if !guard.is_idle() {
        return Err(busy.into());
    }
    let HotkeyRuntime {
        input_menu,
        recorder,
        ..
    } = &mut *guard;
    Ok(InputMenu {
        current: recorder.selected_label().map(str::to_owned),
        choices: input_menu.refresh(devices, recorder),
    })
}

#[tauri::command]
pub(super) async fn choose_microphone(
    window: tauri::WebviewWindow,
    handle: tauri::State<'_, HotkeyRuntimeHandle>,
    token: String,
) -> Result<Option<String>, String> {
    require_focus(&window)?;
    let shared = runtime(&handle)?;
    let selection = {
        let guard = shared.try_lock().map_err(|_| "Recorder busy.")?;
        if !guard.is_idle() {
            return Err("Finish recording before changing the microphone.".into());
        }
        guard.input_menu.candidate(&token)?
    };
    if let Some(choice) = selection {
        let found = tauri::async_runtime::spawn_blocking(move || audio::inputs::available(&choice))
            .await
            .map_err(|_| "Could not check the microphone.")?;
        if !found {
            return Err("Input unavailable. Refresh and choose again.".into());
        }
    }
    // An async device probe may race refresh, recording or a focus change.
    // Recheck all three before committing even a previously valid token.
    require_focus(&window)?;
    let mut guard = shared.try_lock().map_err(|_| "Recorder busy.")?;
    if !guard.is_idle() {
        return Err("Finish recording before changing the microphone.".into());
    }
    let HotkeyRuntime {
        input_menu,
        recorder,
        ..
    } = &mut *guard;
    input_menu.choose(&token, recorder)?;
    Ok(recorder.selected_label().map(str::to_owned))
}

#[tauri::command]
pub(super) fn begin_practice(
    window: tauri::WebviewWindow,
    handle: tauri::State<'_, HotkeyRuntimeHandle>,
    state: tauri::State<'_, RuntimeSnapshot>,
) -> Result<String, String> {
    main_only(&window)?;
    if !window.is_focused().unwrap_or(false) {
        return Err("Return to the main window to start practice.".into());
    }
    if !state
        .snapshot()
        .settings
        .first_run
        .asr_runtime
        .adapter_ready
    {
        return Err("Choose a downloaded speech model first.".into());
    }
    let runtime = runtime(&handle)?;
    let mut guard = runtime.try_lock().map_err(|_| "Recorder busy.")?;
    if !guard.is_idle() {
        return Err("Finish the current recording first.".into());
    }
    let dir = window
        .path()
        .app_data_dir()
        .map_err(|_| "Private storage unavailable.")?
        .join("practice");
    if dir.is_symlink() || dir.join("sessions").is_symlink() {
        return Err("Private storage unavailable.".into());
    }
    let p = Practice::begin(guard.recorder.practice_recorder(dir))?;
    let token = p.token.clone();
    let expected = token.clone();
    let cutoff = p.recorder.input_cutoff();
    let weak = Arc::downgrade(&runtime);
    // Never leave a microphone running if the webview is suspended.
    std::thread::Builder::new()
        .name("mic-check-timeout".into())
        .spawn(move || {
            std::thread::sleep(Duration::from_secs(30));
            if let Some(gate) = cutoff {
                gate.close();
            }
            if let Some(runtime) = weak.upgrade() {
                if let Ok(mut guard) = runtime.lock() {
                    if guard.practice.as_ref().is_some_and(|p| p.token == expected) {
                        guard.practice.take();
                    }
                }
            }
        })
        .map_err(|_| "Cannot schedule the practice timeout.")?;
    guard.practice = Some(p);
    Ok(token)
}

#[tauri::command]
pub(super) async fn finish_practice(
    window: tauri::WebviewWindow,
    handle: tauri::State<'_, HotkeyRuntimeHandle>,
    state: tauri::State<'_, RuntimeSnapshot>,
    token: String,
    cancel: bool,
) -> Result<Option<PracticeResult>, String> {
    main_only(&window)?;
    let runtime = runtime(&handle)?;
    let result = tauri::async_runtime::spawn_blocking(move || {
        let mut r = runtime.lock().map_err(|_| "Recorder unavailable")?;
        let p = r
            .practice
            .take_if(|p| p.token == token)
            .ok_or("Practice ended. Try again.")?;
        if cancel {
            return Ok(None);
        }
        p.finish(&mut *r.processor).map(Some)
    })
    .await
    .map_err(|_| "Practice interrupted.")??;
    apply_practice_proof(&state, &result);
    Ok(result)
}

fn apply_practice_proof(state: &RuntimeSnapshot, result: &Option<PracticeResult>) {
    // Practice has no delivery target. It proves microphone input only.
    if result.is_some() {
        state.mark_microphone_permission_ready();
    }
}

#[tauri::command]
pub(super) fn microphone_status(
    window: tauri::WebviewWindow,
    handle: tauri::State<'_, HotkeyRuntimeHandle>,
    token: String,
) -> Result<Option<audio::MicStatus>, String> {
    main_only(&window)?;
    let runtime = runtime(&handle)?;
    let r = runtime.try_lock().map_err(|_| "Busy")?;
    if let Some(p) = &r.practice {
        return Ok((p.token == token)
            .then(|| p.recorder.mic_status())
            .flatten());
    }
    Ok((r
        .recorder
        .active_session_id()
        .is_some_and(|id| id.0.to_string() == token))
    .then(|| r.recorder.mic_status())
    .flatten())
}
#[tauri::command]
pub(super) fn pause_dictation(
    window: tauri::WebviewWindow,
    handle: tauri::State<'_, HotkeyRuntimeHandle>,
    token: String,
    paused: bool,
) -> Result<(), String> {
    main_only(&window)?;
    let runtime = runtime(&handle)?;
    let mut r = runtime.try_lock().map_err(|_| "Recorder busy.")?;
    if !r
        .recorder
        .active_session_id()
        .is_some_and(|id| id.0.to_string() == token)
    {
        return Err("This recording has ended.".into());
    }
    r.recorder.set_capture_paused(paused)
}

#[cfg(test)]
mod tests {
    use super::*;
    struct PracticeSpeech;
    impl pipeline::CaptureProcessor for PracticeSpeech {
        fn set_cleanup_dial(&mut self, dial: CleanupDial) {
            assert_eq!(dial, CleanupDial::Raw);
        }

        fn process_capture(
            &mut self,
            summary: &audio::CaptureSessionSummary,
        ) -> Result<Vec<events::SessionEvent>, pipeline::PipelineError> {
            assert!(summary.wal_path.exists());
            Ok(vec![
                summary.audio_persisted_event(),
                events::SessionEvent::RawFinal {
                    id: summary.id,
                    text: "um hello captain".into(),
                },
            ])
        }
    }

    #[test]
    fn practice_returns_both_versions_and_removes_audio_outside_history() {
        let root = std::env::temp_dir().join(ulid::Ulid::new().to_string());
        let p = Practice::begin(audio::WalCaptureRuntime::new_wal_only(
            root.join("practice"),
        ))
        .unwrap();
        let path = p.path.clone();
        let result = p.finish(&mut PracticeSpeech).unwrap();
        assert_eq!(result.raw, "um hello captain");
        assert_eq!(
            result.light,
            cleanup::clean_text(&result.raw, CleanupDial::Light).text
        );
        assert!(!path.exists());
        assert!(!root.join("sessions").exists());
        assert!(!root.join("history.sqlite3").exists());
        let state = RuntimeSnapshot::default();
        apply_practice_proof(&state, &None);
        assert!(
            !state
                .snapshot()
                .settings
                .first_run
                .microphone_permission_ready
        );
        apply_practice_proof(&state, &Some(result));
        let proof = state.snapshot().settings.first_run;
        assert!(proof.microphone_permission_ready);
        assert!(!proof.first_dictation_completed);
        assert!(!proof.input_permission_ready);
        assert!(!proof.ready_to_dictate());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn cancelled_practice_deletes_only_its_own_recording() {
        let root = std::env::temp_dir().join(ulid::Ulid::new().to_string());
        let p = Practice::begin(audio::WalCaptureRuntime::new_wal_only(
            root.join("practice"),
        ))
        .unwrap();
        let path = p.path.clone();
        assert!(path.exists());
        let sibling = path.with_file_name("untouched.wav");
        std::fs::write(&sibling, b"other").unwrap();
        drop(p);
        assert!(!path.exists());
        std::fs::write(&path, b"orphan").unwrap();
        sweep(&root);
        assert!(!path.exists());
        assert!(sibling.exists());
        std::fs::remove_dir_all(root).unwrap()
    }
}
