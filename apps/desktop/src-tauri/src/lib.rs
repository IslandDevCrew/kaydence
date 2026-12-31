//! Kaydence backend library — the real product (root `AGENTS.md`).
//!
//! Wires the pipeline modules and the Tauri app shell. The runtime path is:
//! hotkeys -> audio(+VAD) -> engine -> cleanup ->
//! dictionary -> profiles -> inject -> history, with prediction/context as a
//! parallel local-only layer. Stages couple only through `events::SessionEvent`.

#[cfg(desktop)]
use std::path::{Path, PathBuf};
#[cfg(desktop)]
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::atomic::{AtomicU8, Ordering as AtomicOrdering};
use std::sync::Arc;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
#[cfg(desktop)]
use tauri::{Emitter, Manager};

pub mod events;
pub mod privacy_fs;

pub mod audio;
pub mod bench;
#[cfg(desktop)]
mod capture_timer;
pub mod cleanup;
pub mod conductor;
pub mod context;
pub mod diagnostics;
pub mod dictionary;
pub mod engine;
pub mod history;
pub mod hotkeys;
pub mod inject;
pub mod lexicon;
#[cfg(desktop)]
mod live_preview;
pub mod models;
pub mod pipeline;
#[cfg(desktop)]
mod practice;
pub mod prediction;
pub mod profiles;
pub mod settings;

use crate::events::CleanupDial;

pub fn run_bench_json() -> Result<String, bench::BenchError> {
    bench::run_bench_json()
}

/// Live event channel emitted to the capsule/HUD whenever dictation state transitions.
pub const SESSION_STATE_EVENT: &str = "kaydence://session-state";

/// Transient in-memory lifetime (15 seconds) for Secure-Field refused utterances (D9).
pub const SECURE_REFUSAL_TTL_MS: u64 = 15_000;

/// Hourly background retention sweep cadence (D9).
#[cfg(desktop)]
const RETENTION_SWEEP_INTERVAL_SECS: u64 = 60 * 60;

/// Live 10-state capsule snapshot shared across `get_capsule_state` and
/// `"kaydence://session-state"` events.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CapsuleStateSnapshot {
    pub state: String,
    pub text: Option<String>,
    pub raw_text: Option<String>,
    pub reason: Option<String>,
    pub rms: Option<f32>,
    pub latency_ms: Option<u64>,
    pub expires_at_ms: Option<u64>,
    pub utterance_id: Option<String>,
}

impl Default for CapsuleStateSnapshot {
    fn default() -> Self {
        Self {
            state: "idle".to_string(),
            text: None,
            raw_text: None,
            reason: None,
            rms: None,
            latency_ms: None,
            expires_at_ms: None,
            utterance_id: None,
        }
    }
}

/// Held or Secure-Field refused utterance surfaced to the capsule recovery UI.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HeldUtteranceDto {
    pub id: String,
    pub text: String,
    pub raw_text: String,
    pub reason: String,
    pub status: String,
    pub created_at_ms: u64,
    pub expires_at_ms: Option<u64>,
    pub transient_only: bool,
    pub target_app: Option<String>,
    #[serde(skip)]
    target_identity: Option<events::AppRef>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryAction {
    Copy,
    Keep,
    Insert,
}

/// Thread-safe live capsule state + transient in-memory Secure-Field refusal buffer
/// + lock-free control-socket status mirror.
#[derive(Debug)]
pub struct CapsuleStateStore {
    #[cfg(desktop)]
    preview: live_preview::Preview,
    snapshot: Mutex<CapsuleStateSnapshot>,
    transient_refused: Mutex<Vec<HeldUtteranceDto>>,
    recovery: Mutex<()>,
    // Never serialize window identifiers. Old or evicted Held items remain copyable.
    retry_windows: Mutex<std::collections::VecDeque<(String, inject::WindowBinding)>>,
    /// Lock-free status byte for `kaydence-ctl record status` (`0=idle`, `1=recording`, `2=finalizing`).
    control_status: AtomicU8,
}

impl Default for CapsuleStateStore {
    fn default() -> Self {
        Self {
            #[cfg(desktop)]
            preview: live_preview::Preview::default(),
            snapshot: Mutex::new(CapsuleStateSnapshot::default()),
            transient_refused: Mutex::new(Vec::new()),
            recovery: Mutex::new(()),
            retry_windows: Mutex::default(),
            control_status: AtomicU8::new(0),
        }
    }
}

impl CapsuleStateStore {
    #[cfg(desktop)]
    fn remember_window(&self, id: &str, window: &inject::WindowBinding) {
        let mut entries = self.retry_windows.lock().unwrap_or_else(|e| e.into_inner());
        entries.retain(|(key, _)| key != id);
        if window.available() {
            entries.push_front((id.to_owned(), window.clone()));
            entries.truncate(32);
        }
    }

    fn forget_window(&self, id: &str) {
        self.retry_windows
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|(key, _)| key != id);
    }

    fn retry_window(&self, id: &str) -> Option<inject::WindowBinding> {
        self.retry_windows
            .lock()
            .ok()?
            .iter()
            .find(|(key, _)| key == id)
            .map(|(_, window)| window.clone())
    }

    pub fn snapshot(&self, now_ms: u64) -> CapsuleStateSnapshot {
        self.prune_expired(now_ms);
        let mut guard = self
            .snapshot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard.state == "refused"
            && guard
                .expires_at_ms
                .is_some_and(|expires_at| expires_at <= now_ms)
        {
            *guard = CapsuleStateSnapshot::default();
        }
        guard.clone()
    }

    pub fn set_snapshot(&self, next: CapsuleStateSnapshot) -> CapsuleStateSnapshot {
        let code = match next.state.as_str() {
            "arming" | "listening" => 1,
            "processing" => 2,
            _ => 0,
        };
        self.control_status.store(code, AtomicOrdering::Release);
        let mut guard = self
            .snapshot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = next.clone();
        next
    }

    pub fn set_control_status_label(&self, label: &str) {
        let code = match label {
            "recording" => 1,
            "finalizing" => 2,
            _ => 0,
        };
        self.control_status.store(code, AtomicOrdering::Release);
    }

    pub fn control_status_label(&self) -> &'static str {
        match self.control_status.load(AtomicOrdering::Acquire) {
            1 => "recording",
            2 => "finalizing",
            _ => "idle",
        }
    }

    pub fn record_transient_refusal(
        self: &Arc<Self>,
        entry: HeldUtteranceDto,
    ) -> CapsuleStateSnapshot {
        let now_ms = entry.created_at_ms;
        self.prune_expired(now_ms);
        let snap = CapsuleStateSnapshot {
            state: "refused".to_string(),
            text: None,
            raw_text: None,
            reason: Some(entry.reason.clone()),
            rms: None,
            latency_ms: None,
            expires_at_ms: entry.expires_at_ms,
            utterance_id: Some(entry.id.clone()),
        };
        let mut items = self
            .transient_refused
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        items.retain(|existing| existing.id != entry.id);
        // Only a deliberate Keep may expose text to the WebView. Expire the
        // Rust copy even if nobody opens the window or queries the store.
        let id = entry.id.clone();
        items.insert(0, entry);
        drop(items);
        let store = Arc::downgrade(self);
        let result = self.set_snapshot(snap);
        let timer = std::thread::Builder::new().spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(SECURE_REFUSAL_TTL_MS));
            if let Some(store) = store.upgrade() {
                store.expire_refusal(&id);
            }
        });
        if timer.is_err() {
            if let Some(id) = result.utterance_id.as_deref() {
                self.expire_refusal(id);
            }
            return self.snapshot(now_ms);
        }
        result
    }

    fn expire_refusal(&self, id: &str) {
        let mut items = self
            .transient_refused
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let before = items.len();
        items.retain(|item| item.id != id || item.status != "refused");
        if items.len() != before {
            self.forget_window(id);
            self.clear_if_matching_utterance(id);
        }
    }

    pub fn list_transient(&self, now_ms: u64) -> Vec<HeldUtteranceDto> {
        self.prune_expired(now_ms);
        self.transient_refused
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .filter(|item| item.status == "held")
            .cloned()
            .map(|mut entry| {
                if self.retry_window(&entry.id).is_none() {
                    entry.target_app = None;
                }
                entry
            })
            .collect()
    }

    pub fn resolve_transient_recovery(
        &self,
        id: &str,
        action: RecoveryAction,
        now_ms: u64,
    ) -> Option<HeldUtteranceDto> {
        self.prune_expired(now_ms);
        let mut items = self
            .transient_refused
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let pos = items.iter().position(|item| item.id == id)?;
        let is_refused = items[pos].status == "refused";

        if !is_refused {
            // A delayed duplicate Keep remains a Keep, even after the first
            // request made the card visible. Only explicit Insert may type.
            return Some(items[pos].clone());
        }
        if action == RecoveryAction::Keep {
            // `[Keep held]` in memory for this session (clears the 15s countdown
            // while remaining transient-only — still never written to SQLite).
            items[pos].expires_at_ms = None;
            items[pos].status = "held".to_string();
            let entry = items[pos].clone();
            drop(items);
            let mut snap = self
                .snapshot
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if snap.utterance_id.as_deref() == Some(id) {
                snap.state = "held".to_string();
                snap.text = Some(entry.text.clone());
                snap.expires_at_ms = None;
            }
            Some(entry)
        } else {
            None
        }
    }

    fn mark_delivery_unconfirmed(&self, id: &str) {
        let mut items = self
            .transient_refused
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(item) = items.iter_mut().find(|item| item.id == id) {
            self.forget_window(id);
            item.target_identity = None;
            item.target_app = None;
            item.reason = "delivery_unconfirmed".into();
        }
    }

    pub fn discard_transient(&self, id: &str, now_ms: u64) -> bool {
        self.prune_expired(now_ms);
        let mut items = self
            .transient_refused
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let before = items.len();
        items.retain(|item| item.id != id);
        let removed = items.len() < before;
        drop(items);
        if removed {
            self.forget_window(id);
            self.clear_if_matching_utterance(id);
        }
        removed
    }

    fn clear_if_matching_utterance(&self, id: &str) {
        let mut snap = self
            .snapshot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if snap.utterance_id.as_deref() == Some(id) {
            *snap = CapsuleStateSnapshot::default();
        }
    }

    fn prune_expired(&self, now_ms: u64) {
        let mut items = self
            .transient_refused
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        items.retain(|item| {
            let keep = item.expires_at_ms.map_or(true, |exp| exp > now_ms);
            if !keep {
                self.forget_window(&item.id);
            }
            keep
        });
    }
}

#[cfg(desktop)]
fn emit_capsule_state<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    snapshot: &CapsuleStateSnapshot,
) {
    let _ = app.emit(SESSION_STATE_EVENT, snapshot);
}

fn any_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(u128::from(u64::MAX)) as u64
}

/// Initial app/config snapshot for the presentation layer.
#[tauri::command]
fn app_snapshot(state: tauri::State<'_, RuntimeSnapshot>) -> settings::AppSnapshot {
    state.snapshot()
}

#[tauri::command]
fn select_asr_model(
    app: tauri::AppHandle,
    model_id: String,
    state: tauri::State<'_, RuntimeSnapshot>,
    runtime: tauri::State<'_, HotkeyRuntimeHandle>,
) -> Result<settings::AppSnapshot, String> {
    #[cfg(desktop)]
    {
        use tauri::Manager;

        runtime
            .ensure_idle_for_asr_update()
            .map_err(|err| err.to_string())?;
        let app_data_dir = app
            .path()
            .app_data_dir()
            .map_err(|err| format!("App data directory unavailable: {err}"))?;
        state.set_settings_store(&app_data_dir);
        state
            .select_asr_model(&model_id)
            .map_err(|err| err.to_string())?;
        let snapshot = state
            .refresh_models(&models::source_tree_registry_path(), &app_data_dir)
            .map_err(|err| err.to_string())?;
        complete_asr_runtime_update(
            &state,
            apply_selected_asr_to_runtime(&snapshot, &app_data_dir, &runtime),
        )
    }

    #[cfg(not(desktop))]
    {
        let _ = app;
        let _ = runtime;
        state
            .select_asr_model(&model_id)
            .map_err(|err| err.to_string())
    }
}

#[tauri::command]
fn set_hotkey_mode(
    app: tauri::AppHandle,
    state: tauri::State<'_, RuntimeSnapshot>,
    runtime: tauri::State<'_, HotkeyRuntimeHandle>,
    mode: String,
) -> Result<settings::AppSnapshot, String> {
    let mode = settings::HotkeyModeSetting::parse(&mode).map_err(|err| err.to_string())?;

    #[cfg(desktop)]
    {
        use tauri::Manager;

        let app_data_dir = app
            .path()
            .app_data_dir()
            .map_err(|err| format!("App data directory unavailable: {err}"))?;
        state
            .set_hotkey_mode(mode, &app_data_dir, &runtime)
            .map_err(|err| err.to_string())
    }

    #[cfg(not(desktop))]
    {
        let _ = app;
        let _ = runtime;
        Ok(state.apply_hotkey_mode(mode))
    }
}

#[tauri::command]
fn set_hotkey_binding(
    app: tauri::AppHandle,
    state: tauri::State<'_, RuntimeSnapshot>,
    runtime: tauri::State<'_, HotkeyRuntimeHandle>,
    binding: String,
) -> Result<settings::AppSnapshot, String> {
    let binding = settings::normalize_hotkey_binding(&binding).map_err(|err| err.to_string())?;

    #[cfg(desktop)]
    {
        use tauri::Manager;

        let app_data_dir = app
            .path()
            .app_data_dir()
            .map_err(|err| format!("App data directory unavailable: {err}"))?;
        state
            .set_hotkey_binding(&binding, &app, &app_data_dir, &runtime)
            .map_err(|err| err.to_string())
    }

    #[cfg(not(desktop))]
    {
        let _ = app;
        let _ = runtime;
        Ok(state.apply_hotkey_binding(&binding))
    }
}

#[tauri::command]
fn set_cleanup_dial(
    app: tauri::AppHandle,
    state: tauri::State<'_, RuntimeSnapshot>,
    runtime: tauri::State<'_, HotkeyRuntimeHandle>,
    dial: String,
) -> Result<settings::AppSnapshot, String> {
    let dial = settings::parse_cleanup_dial(&dial).map_err(|err| err.to_string())?;

    #[cfg(desktop)]
    {
        use tauri::Manager;

        let app_data_dir = app
            .path()
            .app_data_dir()
            .map_err(|err| format!("App data directory unavailable: {err}"))?;
        state
            .set_cleanup_dial(dial, &app_data_dir, &runtime)
            .map_err(|err| err.to_string())
    }

    #[cfg(not(desktop))]
    {
        let _ = app;
        let _ = runtime;
        Ok(state.apply_cleanup_dial(dial))
    }
}

#[cfg(desktop)]
fn cleanup_profiles(rules: &[settings::AppCleanupRule]) -> profiles::ProfileStore {
    profiles::ProfileStore::with_profiles(
        rules
            .iter()
            .map(|rule| {
                profiles::AppProfile::user_edited(
                    "app-cleanup",
                    rule.app.name.clone(),
                    vec![rule.app.id.clone()],
                    rule.dial,
                )
            })
            .collect(),
    )
}

#[tauri::command]
fn list_app_cleanup_rules(app: tauri::AppHandle) -> Result<Vec<settings::AppCleanupRule>, String> {
    use tauri::Manager;
    let root = app.path().app_data_dir().map_err(|e| e.to_string())?;
    settings::SettingsStore::new(root)
        .load()
        .map(|file| file.app_cleanup_rules)
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn set_app_cleanup_rule(
    app: tauri::AppHandle,
    runtime: tauri::State<'_, HotkeyRuntimeHandle>,
    target: events::AppRef,
    dial: Option<CleanupDial>,
) -> Result<Vec<settings::AppCleanupRule>, String> {
    #[cfg(desktop)]
    {
        let root = app.path().app_data_dir().map_err(|e| e.to_string())?;
        let rules = settings::SettingsStore::new(root)
            .set_app_cleanup_rule(target, dial)
            .map_err(|e| e.to_string())?;
        let live = runtime
            .inner
            .lock()
            .map_err(|_| "Runtime unavailable")?
            .clone();
        if let Some(live) = live {
            // An ongoing capture owns its cloned target until release.
            let mut guard = live.lock().map_err(|_| "Runtime unavailable")?;
            guard.target_resolver = Box::new(profiles::SessionTargetResolver::new(
                profiles::PlatformFrontmostAppDetector::default(),
                cleanup_profiles(&rules),
            ));
        }
        Ok(rules)
    }
    #[cfg(not(desktop))]
    {
        let _ = (app, runtime, target, dial);
        Err("App cleanup requires desktop dictation".into())
    }
}

#[tauri::command]
fn refresh_model_readiness(
    app: tauri::AppHandle,
    state: tauri::State<'_, RuntimeSnapshot>,
    runtime: tauri::State<'_, HotkeyRuntimeHandle>,
) -> Result<settings::AppSnapshot, String> {
    #[cfg(desktop)]
    {
        use tauri::Manager;

        runtime
            .ensure_idle_for_asr_update()
            .map_err(|err| err.to_string())?;
        let app_data_dir = app
            .path()
            .app_data_dir()
            .map_err(|err| format!("App data directory unavailable: {err}"))?;
        let snapshot = state
            .refresh_models_from_app_data(&app_data_dir)
            .map_err(|err| err.to_string())?;
        complete_asr_runtime_update(
            &state,
            apply_selected_asr_to_runtime(&snapshot, &app_data_dir, &runtime),
        )
    }

    #[cfg(not(desktop))]
    {
        Ok(state.snapshot())
    }
}

#[tauri::command]
fn install_model_artifact(
    app: tauri::AppHandle,
    state: tauri::State<'_, RuntimeSnapshot>,
    runtime: tauri::State<'_, HotkeyRuntimeHandle>,
    model_id: String,
    source_path: String,
) -> Result<settings::AppSnapshot, String> {
    #[cfg(desktop)]
    {
        use tauri::Manager;

        runtime
            .ensure_idle_for_asr_update()
            .map_err(|err| err.to_string())?;
        let app_data_dir = app
            .path()
            .app_data_dir()
            .map_err(|err| format!("App data directory unavailable: {err}"))?;
        let snapshot = state
            .install_model_artifact(
                &models::source_tree_registry_path(),
                &app_data_dir,
                &model_id,
                &PathBuf::from(source_path),
            )
            .map_err(|err| err.to_string())?;
        complete_asr_runtime_update(
            &state,
            apply_selected_asr_to_runtime(&snapshot, &app_data_dir, &runtime),
        )
    }

    #[cfg(not(desktop))]
    {
        let _ = app;
        let _ = runtime;
        let _ = model_id;
        let _ = source_path;
        Ok(state.snapshot())
    }
}

#[tauri::command]
fn first_run_model_download_preflight(
    app: tauri::AppHandle,
    state: tauri::State<'_, RuntimeSnapshot>,
    model_id: String,
) -> Result<settings::FirstRunModelDownloadPreflight, String> {
    #[cfg(desktop)]
    {
        use tauri::Manager;

        let app_data_dir = app
            .path()
            .app_data_dir()
            .map_err(|err| format!("App data directory unavailable: {err}"))?;
        state
            .model_download_preflight(
                &models::source_tree_registry_path(),
                &app_data_dir,
                &model_id,
            )
            .map_err(|err| err.to_string())
    }

    #[cfg(not(desktop))]
    {
        let _ = app;
        let _ = state;
        let _ = model_id;
        Err("Model download preflight requires the desktop runtime".to_string())
    }
}

/// Result of an actual first-run model fetch (P1-P0-8, ADR-0017).
#[derive(Debug, Clone, serde::Serialize)]
pub struct FirstRunModelDownloadResult {
    pub model_id: String,
    pub path: String,
    pub size_bytes: u64,
    pub snapshot: settings::AppSnapshot,
}

/// Perform the first-run "model download" step: fetch a registry-pinned model
/// through the reviewed downloader (ADR-0017) and verify sha256 before install.
/// Feature-gated `model-download` — the default build has no fetch surface and
/// returns an explicit unavailable error rather than silently doing nothing.
#[tauri::command]
async fn first_run_model_download(
    app: tauri::AppHandle,
    state: tauri::State<'_, RuntimeSnapshot>,
    runtime: tauri::State<'_, HotkeyRuntimeHandle>,
    model_id: String,
) -> Result<FirstRunModelDownloadResult, String> {
    #[cfg(all(desktop, feature = "model-download"))]
    {
        use tauri::Manager;

        runtime
            .ensure_idle_for_asr_update()
            .map_err(|err| err.to_string())?;
        let app_data_dir = app
            .path()
            .app_data_dir()
            .map_err(|err| format!("App data directory unavailable: {err}"))?;
        let registry = models::ModelRegistry::load(&models::source_tree_registry_path())
            .map_err(|err| err.to_string())?;
        let entry = registry
            .require(model_id.trim())
            .map_err(|err| err.to_string())?
            .clone();
        let models_dir = app_data_dir.join("models");
        let outcome = tauri::async_runtime::spawn_blocking(move || {
            models::download::download_and_install(&entry, &models_dir)
        })
        .await
        .map_err(|err| format!("Model download task failed: {err}"))?
        .map_err(|err| err.to_string())?;
        let snapshot = state
            .refresh_models_from_app_data(&app_data_dir)
            .map_err(|err| err.to_string())?;
        let snapshot = complete_asr_runtime_update(
            &state,
            apply_selected_asr_to_runtime(&snapshot, &app_data_dir, &runtime),
        )?;
        Ok(FirstRunModelDownloadResult {
            model_id: outcome.id,
            path: outcome.path.display().to_string(),
            size_bytes: outcome.size_bytes,
            snapshot,
        })
    }

    #[cfg(not(all(desktop, feature = "model-download")))]
    {
        let _ = (app, state, runtime, model_id);
        Err("Model download is unavailable in this build; enable the `model-download` feature (ADR-0017).".to_string())
    }
}

#[tauri::command]
fn first_run_permission_action(
    requirement_id: String,
) -> Result<settings::FirstRunPermissionActionOutcome, String> {
    settings::first_run_permission_action(&requirement_id).map_err(|err| err.to_string())
}

#[tauri::command]
fn open_first_run_permission_settings(
    requirement_id: String,
) -> Result<settings::FirstRunPermissionSettingsOpenOutcome, String> {
    let action =
        settings::first_run_permission_action(&requirement_id).map_err(|err| err.to_string())?;

    let Some(target) = action.settings_target.as_deref() else {
        return settings::first_run_permission_settings_open_outcome(&requirement_id, false)
            .map_err(|err| err.to_string());
    };

    #[cfg(desktop)]
    {
        open_os_settings_target(target)?;
        settings::first_run_permission_settings_open_outcome(&requirement_id, true)
            .map_err(|err| err.to_string())
    }

    #[cfg(not(desktop))]
    {
        let _ = target;
        settings::first_run_permission_settings_open_outcome(&requirement_id, false)
            .map_err(|err| err.to_string())
    }
}

#[cfg(desktop)]
fn open_os_settings_target(target: &str) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        let mut command = std::process::Command::new("/usr/bin/open");
        command.arg(target);
        run_settings_open_command(&mut command, target)
    }

    #[cfg(target_os = "windows")]
    {
        let mut command = std::process::Command::new("cmd");
        command.args(["/C", "start", "", target]);
        run_settings_open_command(&mut command, target)
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let mut command = std::process::Command::new("xdg-open");
        command.arg(target);
        run_settings_open_command(&mut command, target)
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows", unix)))]
    {
        let _ = target;
        Err(
            "This platform does not expose a settings opener for first-run permissions."
                .to_string(),
        )
    }
}

#[cfg(desktop)]
fn run_settings_open_command(
    command: &mut std::process::Command,
    target: &str,
) -> Result<(), String> {
    let status = command
        .status()
        .map_err(|err| format!("Could not open OS settings target {target}: {err}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!(
            "OS settings target {target} exited with status {status}"
        ))
    }
}

#[tauri::command]
fn refresh_first_run_runtime_proofs(
    state: tauri::State<'_, RuntimeSnapshot>,
    runtime: tauri::State<'_, HotkeyRuntimeHandle>,
) -> settings::AppSnapshot {
    apply_hotkey_first_run_proof_to_snapshot(&state, runtime.take_first_run_proof());
    apply_platform_permission_proofs_to_snapshot(&state, &inject::platform_permission_proofs());
    state.snapshot()
}

#[tauri::command]
fn export_first_run_proof_plan(
    app: tauri::AppHandle,
    state: tauri::State<'_, RuntimeSnapshot>,
) -> Result<settings::FirstRunProofExportOutcome, String> {
    #[cfg(desktop)]
    {
        use tauri::Manager;

        let app_data_dir = app
            .path()
            .app_data_dir()
            .map_err(|err| format!("App data directory unavailable: {err}"))?;
        export_first_run_proof_plan_to_app_data(&state.snapshot(), &app_data_dir, current_unix_ms())
            .map_err(|err| err.to_string())
    }

    #[cfg(not(desktop))]
    {
        let _ = app;
        let _ = state;
        Ok(settings::FirstRunProofExportOutcome {
            exported: false,
            json_path: None,
            item_count: 0,
        })
    }
}

#[tauri::command]
fn recent_history(
    app: tauri::AppHandle,
    state: tauri::State<'_, RuntimeSnapshot>,
    limit: Option<usize>,
) -> Result<Vec<history::HistorySession>, String> {
    #[cfg(desktop)]
    {
        use tauri::Manager;

        let retention_days = state.snapshot().settings.privacy.history_retention_days;
        let app_data_dir = app
            .path()
            .app_data_dir()
            .map_err(|err| format!("App data directory unavailable: {err}"))?;
        let mut store =
            history::HistoryStore::open(&app_data_dir).map_err(|err| err.to_string())?;
        // Defer destructive housekeeping while a writer owns a capture.
        if let Ok(result) = app
            .state::<HotkeyRuntimeHandle>()
            .while_capture_idle(|| Ok(store.sweep_retention(retention_days, &app_data_dir)))
        {
            result.map_err(|err| err.to_string())?;
        }
        store
            .list_recent(limit.unwrap_or(5).clamp(1, 20))
            .map_err(|err| err.to_string())
    }

    #[cfg(not(desktop))]
    {
        let _ = app;
        let _ = state;
        let _ = limit;
        Ok(Vec::new())
    }
}

#[cfg(desktop)]
fn audio_cleanup_marker(sessions: &Path, id: events::SessionId) -> PathBuf {
    // Keep exclusions outside the directory whose stale files are swept.
    // A marker is empty. It records neither the destination nor the reason.
    sessions.with_file_name(format!("{}.erase-audio", id.0))
}

#[cfg(desktop)]
fn audio_exclusions(sessions: &Path, id: events::SessionId) -> [PathBuf; 2] {
    [
        audio_cleanup_marker(sessions, id),
        sessions.join(format!("{}.erase-audio", id.0)),
    ]
}

#[cfg(desktop)]
fn exclude_from_recovery(sessions: &Path, id: events::SessionId) -> bool {
    // The already-open recording directory may still be writable when
    // marking the parent fails. Never follow a redirected sessions directory.
    audio_exclusions(sessions, id)
        .iter()
        .enumerate()
        .any(|(index, marker)| {
            (index == 0 || sessions.symlink_metadata().is_ok_and(|m| m.is_dir()))
                && (marker.symlink_metadata().is_ok_and(|m| m.is_file())
                    || privacy_fs::write_private_file(marker, b"").is_ok())
        })
}

/// If the filesystem has no space for either marker, move the open WAL
/// out of the recovery namespace *at the observation*, before a crash can
/// turn a private session into ordinary audio. The recorder owns the handle.
#[cfg(desktop)]
fn protect_active_recording(sessions: &Path, id: events::SessionId) -> bool {
    if !sessions.symlink_metadata().is_ok_and(|m| m.is_dir()) {
        return false;
    }
    let wav = sessions.join(format!("{}.wav", id.0));
    let protected = wav.with_extension("erase");
    if !wav.symlink_metadata().is_ok_and(|m| m.is_file()) {
        return matches!(wav.try_exists(), Ok(false))
            && protected.symlink_metadata().is_ok_and(|m| m.is_file());
    }
    if exclude_from_recovery(sessions, id) {
        return true;
    }
    if matches!(protected.try_exists(), Ok(false)) && std::fs::rename(&wav, protected).is_ok() {
        return true;
    }
    // The last fallback is to unlink immediately and abort the capture.
    // Never continue recording or decode after a failed protection attempt.
    let _ = std::fs::remove_file(wav);
    false
}

#[cfg(desktop)]
fn clear_audio_exclusions(sessions: &Path, id: events::SessionId) {
    let [parent, sibling] = audio_exclusions(sessions, id);
    let _ = std::fs::remove_file(parent);
    if sessions.symlink_metadata().is_ok_and(|m| m.is_dir()) {
        let _ = std::fs::remove_file(sibling);
    }
}

#[cfg(desktop)]
fn erase_recording(path: &Path) -> bool {
    audio::wal::zeroize_and_remove_wal(path).is_ok() && !path.try_exists().unwrap_or(true)
}

#[cfg(desktop)]
fn retire_recording(
    sessions: &Path,
    id: events::SessionId,
    erase: impl FnOnce(&Path) -> bool,
) -> bool {
    let excluded = exclude_from_recovery(sessions, id);
    if !sessions.symlink_metadata().is_ok_and(|m| m.is_dir()) {
        return false;
    }
    let wav = sessions.join(format!("{}.wav", id.0));
    let quarantined = wav.with_extension("erase");
    let erased = erase(&wav);
    if erased && erase_recording(&quarantined) {
        clear_audio_exclusions(sessions, id);
        return true;
    }
    if !excluded {
        // A read-only app-data root can still have a writable sessions folder.
        // Keep a failed deletion out of the WAV import path in that case.
        let _ = std::fs::rename(&wav, wav.with_extension("erase"));
    }
    false
}

#[cfg(desktop)]
fn recover_history_audio(
    store: &mut history::HistoryStore,
    app_data_dir: &Path,
) -> Result<usize, HistoryRecoveryError> {
    recover_history_audio_with(store, app_data_dir, erase_recording)
}

#[cfg(desktop)]
fn recover_history_audio_with(
    store: &mut history::HistoryStore,
    app_data_dir: &Path,
    erase: impl Fn(&Path) -> bool,
) -> Result<usize, HistoryRecoveryError> {
    let sessions_dir = app_data_dir.join("sessions");
    if !sessions_dir.symlink_metadata().is_ok_and(|m| m.is_dir()) {
        return Ok(0);
    }

    // Retry interrupted secure-field and ephemeral cleanup before scanning
    // for orphan audio. Unremovable files remain excluded on every launch.
    for entry in std::fs::read_dir(app_data_dir)?.chain(std::fs::read_dir(&sessions_dir)?) {
        let marker = entry?.path();
        if marker.extension().and_then(|e| e.to_str()) != Some("erase-audio") {
            continue;
        }
        let Some(id) = session_id_from_wal_path(&marker) else {
            continue;
        };
        if !audio_exclusions(&sessions_dir, id).contains(&marker) {
            continue;
        }
        let erased = erase(&sessions_dir.join(format!("{}.wav", id.0)));
        // A preview can discover secure focus after Started. A crash before
        // release must not leave that empty capture in the history list.
        if store.get_session(id)?.is_some_and(|row| {
            row.started_ms.is_some() && row.event_count == 1 && row.injected_method.is_none()
        }) {
            store.delete_session(id)?;
        } else if erased {
            store.clear_session_audio_path(id)?;
        }
        if erased {
            let _ = std::fs::remove_file(marker);
        }
    }
    let mut surfaced = 0;
    for entry in std::fs::read_dir(&sessions_dir)? {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        let path = entry.path();
        let Some(session_id) = session_id_from_wal_path(&path) else {
            continue;
        };
        if path.extension().and_then(|e| e.to_str()) == Some("erase") {
            if store.get_session(session_id)?.is_some_and(|row| {
                row.started_ms.is_some() && row.event_count == 1 && row.injected_method.is_none()
            }) {
                store.delete_session(session_id)?;
            }
            erase(&path);
            continue;
        }
        if path.extension().and_then(|e| e.to_str()) != Some("wav")
            || audio_exclusions(&sessions_dir, session_id)
                .iter()
                .any(|p| p.try_exists().unwrap_or(true))
            || store.session_has_audio(session_id)?
        {
            continue;
        }
        let Ok(recovered) = audio::wal::recover(&path) else {
            continue;
        };
        if store.record_recovered_audio(session_id, &recovered.path, recovered.samples)? {
            surfaced += 1;
        }
    }
    Ok(surfaced)
}

#[cfg(desktop)]
fn session_id_from_wal_path(path: &Path) -> Option<events::SessionId> {
    path.file_stem()
        .and_then(|stem| stem.to_str())
        .and_then(|stem| ulid::Ulid::from_string(stem).ok())
        .map(events::SessionId::new)
}

#[cfg(desktop)]
#[derive(Debug, thiserror::Error)]
enum HistoryRecoveryError {
    #[error("history recovery io: {0}")]
    Io(#[from] std::io::Error),
    #[error("audio recovery: {0}")]
    Wal(#[from] audio::wal::WalError),
    #[error("history: {0}")]
    History(#[from] history::HistoryError),
}

#[tauri::command]
fn delete_history_session(
    app: tauri::AppHandle,
    session_id: String,
) -> Result<Vec<history::HistorySession>, String> {
    #[cfg(desktop)]
    {
        use tauri::Manager;

        app.state::<HotkeyRuntimeHandle>().while_capture_idle(|| {
            let app_data_dir = app
                .path()
                .app_data_dir()
                .map_err(|err| format!("App data directory unavailable: {err}"))?;
            let mut store =
                history::HistoryStore::open(&app_data_dir).map_err(|err| err.to_string())?;
            store
                .delete_session_and_audio(&session_id, &app_data_dir)
                .map_err(|err| err.to_string())?;
            app.state::<Arc<CapsuleStateStore>>()
                .forget_window(&session_id);
            store.list_recent(4).map_err(|err| err.to_string())
        })
    }

    #[cfg(not(desktop))]
    {
        let _ = app;
        let _ = session_id;
        Ok(Vec::new())
    }
}

#[tauri::command]
fn export_history_session(
    app: tauri::AppHandle,
    session_id: String,
) -> Result<history::ExportSessionOutcome, String> {
    #[cfg(desktop)]
    {
        use tauri::Manager;

        let session_id = parse_history_session_id(&session_id)?;
        let app_data_dir = app
            .path()
            .app_data_dir()
            .map_err(|err| format!("App data directory unavailable: {err}"))?;
        let store = history::HistoryStore::open(&app_data_dir).map_err(|err| err.to_string())?;
        store
            .export_session(session_id, &app_data_dir)
            .map_err(|err| err.to_string())
    }

    #[cfg(not(desktop))]
    {
        let _ = app;
        let _ = session_id;
        Ok(history::ExportSessionOutcome {
            exported: false,
            json_path: None,
            text_path: None,
        })
    }
}

#[tauri::command]
fn play_history_audio(
    app: tauri::AppHandle,
    session_id: String,
) -> Result<Option<history::HistoryAudioPlayback>, String> {
    #[cfg(desktop)]
    {
        use tauri::Manager;

        let session_id = parse_history_session_id(&session_id)?;
        let app_data_dir = app
            .path()
            .app_data_dir()
            .map_err(|err| format!("App data directory unavailable: {err}"))?;
        let store = history::HistoryStore::open(&app_data_dir).map_err(|err| err.to_string())?;
        store
            .audio_playback(session_id, &app_data_dir)
            .map_err(|err| err.to_string())
    }

    #[cfg(not(desktop))]
    {
        let _ = app;
        let _ = session_id;
        Ok(None)
    }
}

#[tauri::command]
fn purge_history(
    app: tauri::AppHandle,
    capsule: tauri::State<'_, Arc<CapsuleStateStore>>,
) -> Result<history::PurgeHistoryOutcome, String> {
    #[cfg(desktop)]
    {
        use tauri::Manager;

        app.state::<HotkeyRuntimeHandle>().while_capture_idle(|| {
            let app_data_dir = app
                .path()
                .app_data_dir()
                .map_err(|err| format!("App data directory unavailable: {err}"))?;
            let mut store =
                history::HistoryStore::open(&app_data_dir).map_err(|err| err.to_string())?;
            let outcome = store
                .purge_all(&app_data_dir)
                .map_err(|err| err.to_string())?;
            capsule
                .transient_refused
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clear();
            capsule
                .retry_windows
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clear();
            let idle = capsule.set_snapshot(CapsuleStateSnapshot::default());
            emit_capsule_state(&app, &idle);
            Ok(outcome)
        })
    }

    #[cfg(not(desktop))]
    {
        let _ = (app, capsule);
        Ok(history::PurgeHistoryOutcome {
            sessions_deleted: 0,
            audio_files_removed: 0,
            export_files_removed: 0,
        })
    }
}

/// Drafts are scoped to this open cockpit, never a persisted preference.
#[tauri::command]
fn set_live_preview(
    enabled: bool,
    state: tauri::State<'_, RuntimeSnapshot>,
    capsule: tauri::State<'_, Arc<CapsuleStateStore>>,
) -> bool {
    #[cfg(desktop)]
    {
        let status = state.snapshot().settings.first_run.asr_runtime;
        capsule
            .preview
            .set_enabled(enabled && live_preview::supported(&status))
    }
    #[cfg(not(desktop))]
    {
        let _ = (enabled, state, capsule);
        false
    }
}

/// Use the existing cockpit so pinning never creates another transcript reader.
#[tauri::command]
fn pin_listening_view(
    window: tauri::WebviewWindow,
    enabled: bool,
    restore: Option<[u32; 2]>,
    review: Option<bool>,
) -> Result<[u32; 2], String> {
    #[cfg(desktop)]
    {
        let size = window.inner_size().map_err(|e| e.to_string())?;
        let scale = window.scale_factor().map_err(|e| e.to_string())?;
        let prior = size.to_logical::<u32>(scale);
        // Reviewing a held draft only changes height. Keep the original restore
        // size and never change focus or the pin state on a review transition.
        if let Some(open) = review {
            window
                .set_size(tauri::LogicalSize::new(
                    560_u32,
                    if open { 420 } else { 160 },
                ))
                .map_err(|e| e.to_string())?;
            return Ok([prior.width, prior.height]);
        }
        let [width, height] = if enabled {
            [560, 160]
        } else {
            restore.unwrap_or([900, 600])
        };
        window
            .set_always_on_top(enabled)
            .map_err(|e| e.to_string())?;
        if let Err(err) = window.set_size(tauri::LogicalSize::new(width, height)) {
            let _ = window.set_always_on_top(!enabled);
            return Err(err.to_string());
        }
        Ok([prior.width, prior.height])
    }
    #[cfg(not(desktop))]
    {
        let _ = (window, enabled, restore, review);
        Err("Requires a desktop window".into())
    }
}

#[tauri::command]
fn get_capsule_state(
    capsule: tauri::State<'_, Arc<CapsuleStateStore>>,
) -> Result<CapsuleStateSnapshot, String> {
    Ok(capsule.snapshot(any_unix_ms()))
}

#[tauri::command]
fn list_held_utterances(
    app: tauri::AppHandle,
    capsule: tauri::State<'_, Arc<CapsuleStateStore>>,
) -> Result<Vec<HeldUtteranceDto>, String> {
    let mut out = capsule.list_transient(any_unix_ms());

    #[cfg(desktop)]
    {
        use tauri::Manager;

        let app_data_dir = app
            .path()
            .app_data_dir()
            .map_err(|err| format!("App data directory unavailable: {err}"))?;
        let store = history::HistoryStore::open(&app_data_dir).map_err(|err| err.to_string())?;
        let held_sessions = store
            .list_held_sessions(20)
            .map_err(|err| err.to_string())?;
        for session in held_sessions {
            if out.iter().any(|item| item.id == session.id) {
                continue;
            }
            let raw_text = session.raw_text.clone().unwrap_or_default();
            let text = session
                .clean_text
                .clone()
                .filter(|t| !t.trim().is_empty())
                .unwrap_or_else(|| raw_text.clone());
            if text.trim().is_empty() {
                continue;
            }
            let reason = match session.held_reason {
                Some(events::HoldReason::SecureField) => "secure_field",
                Some(events::HoldReason::NoTarget) => "no_focus",
                Some(events::HoldReason::FocusChanged) => "focus_changed",
                None => "held",
            }
            .to_string();
            let has_window = capsule.retry_window(&session.id).is_some();
            out.push(HeldUtteranceDto {
                id: session.id,
                text,
                raw_text,
                reason,
                status: "held".to_string(),
                created_at_ms: session.started_ms.unwrap_or_else(any_unix_ms),
                expires_at_ms: None,
                transient_only: false,
                target_app: session
                    .target_app
                    .filter(|a| has_window && a.id != profiles::UNKNOWN_APP_ID)
                    .map(|a| a.name),
                target_identity: None,
            });
        }
    }

    #[cfg(not(desktop))]
    {
        let _ = app;
    }

    Ok(out)
}

#[cfg(desktop)]
fn cleanup_after_delivery(store: &mut history::HistoryStore, id: events::SessionId) -> bool {
    if store.remove_delivered_audio(id).is_ok() {
        return true;
    }
    if let Some(root) = store.path().and_then(Path::parent) {
        let _ = exclude_from_recovery(&root.join("sessions"), id);
    }
    false
}

/// Persist delivery first. A cleanup failure must never invite the user to
/// insert the same words again or silently discard the audio reference.
#[cfg(desktop)]
fn record_injection_outcome(
    store: &mut history::HistoryStore,
    event: &events::SessionEvent,
    ephemeral: bool,
) -> Result<Option<String>, history::HistoryError> {
    store.record_event(event)?;
    if let events::SessionEvent::Injected { id, .. } = event {
        if ephemeral && !cleanup_after_delivery(store, *id) {
            eprintln!("Delivered session {id:?} has pending recording cleanup");
            return Ok(Some("Sent. Recording cleanup pending.".into()));
        }
    }
    Ok(None)
}

#[cfg(desktop)]
fn retry_target_matches(bound: Option<&events::AppRef>, current: Option<&events::AppRef>) -> bool {
    matches!((bound, current), (Some(a), Some(b))
        if !a.id.trim().is_empty() && a.id != profiles::UNKNOWN_APP_ID && a.id == b.id)
}

#[cfg(desktop)]
fn original_app_is_active(target: Option<&events::AppRef>) -> bool {
    use profiles::FrontmostAppDetector;
    let current = profiles::PlatformFrontmostAppDetector::default().frontmost_app();
    retry_target_matches(target, current.as_ref())
}

#[cfg(desktop)]
fn retry_held_insert(
    store: &mut history::HistoryStore,
    session_id: events::SessionId,
    text: &str,
    injector: &mut dyn inject::TextInjector,
    ephemeral: bool,
    target_ready: impl FnOnce() -> bool,
) -> Result<Option<String>, String> {
    let original = store
        .claim_held_retry(session_id)
        .map_err(|_| "Could not save the delivery attempt. Check History.")?
        .ok_or("This dictation is no longer waiting to be inserted.")?;
    // The storage claim can block. Check the destination after it, as close
    // as possible to the platform's own secure-field and insertion checks.
    if !target_ready() {
        let _ = store.restore_held_retry(session_id, original);
        return Err("Return to the original window or use Copy instead.".into());
    }
    let attempt = inject::delivery_attempt(
        injector,
        session_id,
        text,
        inject::UnknownFieldPolicy::Strict,
        false,
    );
    let outcome = attempt.event;
    match outcome {
        events::SessionEvent::Injected { method, .. } => {
            if let Ok(reason) = record_injection_outcome(store, &outcome, ephemeral) {
                return Ok(reason);
            }
            let _ = store.confirm_held_retry(session_id, method);
            if ephemeral && !cleanup_after_delivery(store, session_id) {
                return Ok(Some(
                    "Sent. History update and recording cleanup pending.".into(),
                ));
            }
            Ok(Some(
                "Sent. History could not save the full delivery record.".into(),
            ))
        }
        events::SessionEvent::Held { .. }
            if !attempt.uncertain
                && store
                    .restore_held_retry(session_id, original)
                    .unwrap_or(false) =>
        {
            Err("Insert unavailable. Text is still held.".into())
        }
        _ => Err("Check the destination before reusing this text from History.".into()),
    }
}

#[cfg(desktop)]
fn retry_transient(
    capsule: &CapsuleStateStore,
    entry: &HeldUtteranceDto,
    injector: &mut dyn inject::TextInjector,
) -> Result<(), String> {
    let window = capsule
        .retry_window(&entry.id)
        .filter(|pin| pin.matches_current())
        .ok_or("Return to the original window or use Copy instead.")?;
    injector.bind_destination(entry.target_identity.as_ref(), &window);
    let attempt = inject::delivery_attempt(
        injector,
        events::SessionId::new(ulid::Ulid::new()),
        &entry.text,
        inject::UnknownFieldPolicy::Strict,
        false,
    );
    if attempt.uncertain {
        capsule.mark_delivery_unconfirmed(&entry.id);
        return Err("Some text may have arrived. Check the destination before copying.".into());
    }
    if !matches!(attempt.event, events::SessionEvent::Injected { .. }) {
        return Err("Insert unavailable. Text is still held.".into());
    }
    Ok(())
}

#[cfg(desktop)]
fn retry_fresh(requested_at_ms: Option<u64>, now_ms: u64) -> bool {
    requested_at_ms
        .and_then(|at| now_ms.checked_sub(at))
        .is_some_and(|age| age <= 1500)
}

#[tauri::command]
async fn recover_held_utterance(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    capsule: tauri::State<'_, Arc<CapsuleStateStore>>,
    state: tauri::State<'_, RuntimeSnapshot>,
    id: String,
    action: RecoveryAction,
    requested_at_ms: Option<u64>,
) -> Result<String, String> {
    let trimmed = id.trim();
    if trimmed.is_empty() {
        return Err("Utterance id cannot be empty".to_string());
    }
    let _claim = capsule
        .recovery
        .try_lock()
        .map_err(|_| "Recovery in progress.")?;
    let recover =
        || recover_while_claimed(&app, &capsule, &state, trimmed, action, requested_at_ms);
    #[cfg(desktop)]
    if action == RecoveryAction::Insert {
        use tauri::Manager;
        if window.is_focused().unwrap_or(true) || !retry_fresh(requested_at_ms, any_unix_ms()) {
            return Err("Focus the receiving app before inserting text.".into());
        }
        // Do not queue behind a decode. Keep captures excluded through the
        // final target check, native action, record update and HUD event.
        return app
            .state::<HotkeyRuntimeHandle>()
            .while_capture_idle(recover);
    }
    recover()
}

fn recover_while_claimed(
    app: &tauri::AppHandle,
    capsule: &CapsuleStateStore,
    state: &RuntimeSnapshot,
    trimmed: &str,
    action: RecoveryAction,
    requested_at_ms: Option<u64>,
) -> Result<String, String> {
    let now_ms = any_unix_ms();

    // 1. Check transient in-memory Secure-Field buffer first.
    if let Some(entry) = capsule.resolve_transient_recovery(trimmed, action, now_ms) {
        match action {
            RecoveryAction::Copy => {
                inject::copy_text_to_clipboard(&entry.text, true).map_err(|err| err.to_string())?;
                #[cfg(desktop)]
                {
                    let snap = capsule.snapshot(now_ms);
                    emit_capsule_state(app, &snap);
                }
            }
            RecoveryAction::Keep => {
                #[cfg(desktop)]
                {
                    let snap = capsule.snapshot(now_ms);
                    emit_capsule_state(app, &snap);
                }
            }
            RecoveryAction::Insert => {
                #[cfg(desktop)]
                {
                    if !original_app_is_active(entry.target_identity.as_ref())
                        || !retry_fresh(requested_at_ms, any_unix_ms())
                    {
                        return Err("Return to the original window or use Copy instead.".into());
                    }
                    retry_transient(capsule, &entry, &mut inject::platform_injector())?;
                    state.mark_retry_delivered();
                    capsule.discard_transient(trimmed, now_ms);
                    let snap = capsule.set_snapshot(CapsuleStateSnapshot {
                        state: "delivered".to_string(),
                        text: Some(entry.text.clone()),
                        raw_text: None,
                        reason: None,
                        rms: None,
                        latency_ms: None,
                        expires_at_ms: None,
                        utterance_id: Some(trimmed.to_string()),
                    });
                    emit_capsule_state(app, &snap);
                }
                #[cfg(not(desktop))]
                {
                    inject::copy_text_to_clipboard(&entry.text, true)
                        .map_err(|err| err.to_string())?;
                }
            }
        }
        return Ok(entry.text);
    }

    // 2. Otherwise recover a persisted non-secure Held utterance from SQLite.
    if action == RecoveryAction::Keep {
        return Err("This protected recording has expired.".into());
    }
    #[cfg(desktop)]
    {
        use tauri::Manager;

        let session_id = parse_history_session_id(trimmed)?;
        let app_data_dir = app
            .path()
            .app_data_dir()
            .map_err(|err| format!("App data directory unavailable: {err}"))?;
        let mut store =
            history::HistoryStore::open(&app_data_dir).map_err(|err| err.to_string())?;
        let session = store
            .get_session(session_id)
            .map_err(|err| err.to_string())?
            .filter(actionable_hold)
            .ok_or_else(|| format!("Held utterance not found: {trimmed}"))?;
        let text = session
            .clean_text
            .or(session.raw_text)
            .filter(|t| !t.trim().is_empty())
            .ok_or_else(|| "Held utterance has no transcript text".to_string())?;

        if action == RecoveryAction::Copy {
            // Copy to clipboard without consuming the Held card (matches preview IPC).
            inject::copy_text_to_clipboard(&text, false).map_err(|err| err.to_string())?;
        } else {
            let mut injector = inject::platform_injector();
            let window = capsule
                .retry_window(trimmed)
                .ok_or("Original window unavailable. Use Copy instead.")?;
            inject::TextInjector::bind_destination(
                &mut injector,
                session.target_app.as_ref(),
                &window,
            );
            let reason = retry_held_insert(
                &mut store,
                session_id,
                &text,
                &mut injector,
                state.snapshot().settings.privacy.ephemeral_wal_enabled,
                || {
                    original_app_is_active(session.target_app.as_ref())
                        && window.matches_current()
                        && retry_fresh(requested_at_ms, any_unix_ms())
                },
            )?;
            capsule.forget_window(trimmed);
            state.mark_retry_delivered();
            let snap = capsule.set_snapshot(CapsuleStateSnapshot {
                state: "delivered".to_string(),
                text: Some(text.clone()),
                raw_text: None,
                reason,
                rms: None,
                latency_ms: None,
                expires_at_ms: None,
                utterance_id: Some(trimmed.to_string()),
            });
            emit_capsule_state(app, &snap);
        }
        Ok(text)
    }

    #[cfg(not(desktop))]
    {
        let _ = (app, state);
        Err(format!("Held utterance not found: {trimmed}"))
    }
}

#[cfg(desktop)]
fn actionable_hold(session: &history::HistorySession) -> bool {
    matches!(
        session.held_reason,
        Some(events::HoldReason::NoTarget | events::HoldReason::FocusChanged)
    ) && session.injected_method.is_none()
        && session.failure.is_none()
}

#[cfg(desktop)]
fn discard_persisted_hold(
    store: &mut history::HistoryStore,
    root: &Path,
    id: &str,
) -> Result<(), String> {
    let session = parse_history_session_id(id)?;
    if !store
        .get_session(session)
        .map_err(|err| err.to_string())?
        .as_ref()
        .is_some_and(actionable_hold)
    {
        return Err("This dictation is no longer held.".into());
    }
    store
        .delete_session_and_audio(id, root)
        .map_err(|err| err.to_string())?;
    Ok(())
}

#[tauri::command]
fn discard_held_utterance(
    app: tauri::AppHandle,
    capsule: tauri::State<'_, Arc<CapsuleStateStore>>,
    id: String,
) -> Result<(), String> {
    let _claim = capsule
        .recovery
        .try_lock()
        .map_err(|_| "Recovery in progress.")?;
    let trimmed = id.trim();
    if trimmed.is_empty() {
        return Err("Utterance id cannot be empty".to_string());
    }
    let now_ms = any_unix_ms();
    if capsule.discard_transient(trimmed, now_ms) {
        #[cfg(desktop)]
        {
            let snap = capsule.snapshot(now_ms);
            emit_capsule_state(&app, &snap);
        }
        return Ok(());
    }

    #[cfg(desktop)]
    {
        use tauri::Manager;

        let app_data_dir = app
            .path()
            .app_data_dir()
            .map_err(|err| format!("App data directory unavailable: {err}"))?;
        app.state::<HotkeyRuntimeHandle>().while_capture_idle(|| {
            let mut store =
                history::HistoryStore::open(&app_data_dir).map_err(|err| err.to_string())?;
            discard_persisted_hold(&mut store, &app_data_dir, trimmed)?;
            capsule.forget_window(trimmed);
            capsule.clear_if_matching_utterance(trimmed);
            emit_capsule_state(&app, &capsule.snapshot(now_ms));
            Ok(())
        })
    }

    #[cfg(not(desktop))]
    {
        let _ = app;
        Ok(())
    }
}

#[tauri::command]
fn list_personal_lexicon(app: tauri::AppHandle) -> Result<Vec<lexicon::LexiconEntryDto>, String> {
    #[cfg(desktop)]
    {
        use tauri::Manager;

        let app_data_dir = app
            .path()
            .app_data_dir()
            .map_err(|err| format!("App data directory unavailable: {err}"))?;
        lexicon::PersonalLexiconStore::new(&app_data_dir)
            .list()
            .map_err(|err| err.to_string())
    }

    #[cfg(not(desktop))]
    {
        let _ = app;
        Ok(Vec::new())
    }
}

#[tauri::command]
fn upsert_personal_lexicon_entry(
    app: tauri::AppHandle,
    runtime: tauri::State<'_, HotkeyRuntimeHandle>,
    spoken: String,
    replacement: String,
    category: Option<String>,
) -> Result<lexicon::LexiconEntryDto, String> {
    #[cfg(desktop)]
    {
        use tauri::Manager;

        let app_data_dir = app
            .path()
            .app_data_dir()
            .map_err(|err| format!("App data directory unavailable: {err}"))?;
        let store = lexicon::PersonalLexiconStore::new(&app_data_dir);
        let entry = store
            .upsert(&spoken, &replacement, category.as_deref())
            .map_err(|err| err.to_string())?;
        if let Ok(pass) = store.to_dictionary_pass() {
            runtime.apply_dictionary_pass(pass);
        }
        Ok(entry)
    }

    #[cfg(not(desktop))]
    {
        let _ = (app, runtime, spoken, replacement, category);
        Err("Personal Lexicon requires the desktop runtime".to_string())
    }
}

#[tauri::command]
fn delete_personal_lexicon_entry(
    app: tauri::AppHandle,
    runtime: tauri::State<'_, HotkeyRuntimeHandle>,
    id: String,
) -> Result<(), String> {
    #[cfg(desktop)]
    {
        use tauri::Manager;

        let app_data_dir = app
            .path()
            .app_data_dir()
            .map_err(|err| format!("App data directory unavailable: {err}"))?;
        let store = lexicon::PersonalLexiconStore::new(&app_data_dir);
        store.delete(&id).map_err(|err| err.to_string())?;
        if let Ok(pass) = store.to_dictionary_pass() {
            runtime.apply_dictionary_pass(pass);
        }
        Ok(())
    }

    #[cfg(not(desktop))]
    {
        let _ = (app, runtime, id);
        Err("Personal Lexicon requires the desktop runtime".to_string())
    }
}

#[tauri::command]
fn get_system_doctor_report(
    state: tauri::State<'_, RuntimeSnapshot>,
    runtime: tauri::State<'_, HotkeyRuntimeHandle>,
) -> Result<diagnostics::SystemDoctorReport, String> {
    apply_hotkey_first_run_proof_to_snapshot(&state, runtime.take_first_run_proof());
    apply_platform_permission_proofs_to_snapshot(&state, &inject::platform_permission_proofs());
    // Hyprland lets us re-read bindings after an edit. On desktops without a
    // query API retain proof from a real record command instead of polling it away.
    if let compositor @ (hotkeys::control::CompositorHotkey::Bound
    | hotkeys::control::CompositorHotkey::NotBound) =
        hotkeys::control::compositor_hotkey_status()
    {
        runtime.report_registration(&state, compositor);
    }
    let snapshot = runtime.diagnostic_snapshot(&state);
    Ok(diagnostics::build_system_doctor_report(
        &snapshot,
        inject::is_platform_secure_input_active(),
    ))
}

#[tauri::command]
fn export_redacted_diagnostics(
    state: tauri::State<'_, RuntimeSnapshot>,
    runtime: tauri::State<'_, HotkeyRuntimeHandle>,
) -> Result<diagnostics::RedactedDiagnosticsBundle, String> {
    apply_hotkey_first_run_proof_to_snapshot(&state, runtime.take_first_run_proof());
    apply_platform_permission_proofs_to_snapshot(&state, &inject::platform_permission_proofs());
    let snapshot = runtime.diagnostic_snapshot(&state);
    let audio_device_count = audio::inputs::diagnostic_count();
    Ok(diagnostics::build_redacted_diagnostics_bundle(
        &snapshot,
        audio_device_count,
    ))
}

#[tauri::command]
fn evaluate_conductor_proposal(
    command_summary: String,
    raw_command: String,
    target_host: Option<String>,
) -> Result<conductor::ConductorProposalEvaluation, String> {
    let host = target_host.unwrap_or_else(|| "local".to_string());
    conductor::evaluate_proposal(&command_summary, &raw_command, &host)
        .map_err(|err| err.to_string())
}

#[tauri::command]
fn record_conductor_decision(
    app: tauri::AppHandle,
    proposal_id: String,
    canonical_hash: String,
    tier: String,
    approved: bool,
    summary: Option<String>,
    target_host: Option<String>,
) -> Result<conductor::ConductorAuditEntry, String> {
    #[cfg(desktop)]
    {
        use tauri::Manager;

        let app_data_dir = app
            .path()
            .app_data_dir()
            .map_err(|err| format!("App data directory unavailable: {err}"))?;
        conductor::ConductorAuditStore::new(&app_data_dir)
            .record_decision(
                &proposal_id,
                &canonical_hash,
                &tier,
                approved,
                summary.as_deref(),
                target_host.as_deref(),
            )
            .map_err(|err| err.to_string())
    }

    #[cfg(not(desktop))]
    {
        let _ = (
            app,
            proposal_id,
            canonical_hash,
            tier,
            approved,
            summary,
            target_host,
        );
        Err("Conductor audit log requires the desktop runtime".to_string())
    }
}

#[tauri::command]
fn list_conductor_audit_log(
    app: tauri::AppHandle,
) -> Result<Vec<conductor::ConductorAuditEntry>, String> {
    #[cfg(desktop)]
    {
        use tauri::Manager;

        let app_data_dir = app
            .path()
            .app_data_dir()
            .map_err(|err| format!("App data directory unavailable: {err}"))?;
        conductor::ConductorAuditStore::new(&app_data_dir)
            .list()
            .map_err(|err| err.to_string())
    }

    #[cfg(not(desktop))]
    {
        let _ = app;
        Ok(Vec::new())
    }
}

#[tauri::command]
fn set_ephemeral_wal(
    app: tauri::AppHandle,
    state: tauri::State<'_, RuntimeSnapshot>,
    runtime: tauri::State<'_, HotkeyRuntimeHandle>,
    enabled: bool,
) -> Result<settings::AppSnapshot, String> {
    #[cfg(desktop)]
    {
        use tauri::Manager;

        let app_data_dir = app
            .path()
            .app_data_dir()
            .map_err(|err| format!("App data directory unavailable: {err}"))?;
        state.set_settings_store(&app_data_dir);
        if let Some(store) = state.settings_store() {
            let mut persisted = store.load().map_err(|err| err.to_string())?;
            persisted.ephemeral_wal_enabled = Some(enabled);
            store.save(&persisted).map_err(|err| err.to_string())?;
        }
        runtime.apply_ephemeral_wal(enabled);
        Ok(state.apply_ephemeral_wal(enabled))
    }

    #[cfg(not(desktop))]
    {
        let _ = (app, runtime);
        Ok(state.apply_ephemeral_wal(enabled))
    }
}

#[tauri::command]
fn set_unknown_focus_policy(
    app: tauri::AppHandle,
    state: tauri::State<'_, RuntimeSnapshot>,
    runtime: tauri::State<'_, HotkeyRuntimeHandle>,
    policy: String,
) -> Result<settings::AppSnapshot, String> {
    let parsed = settings::UnknownFocusPolicy::parse(&policy)
        .ok_or_else(|| format!("Invalid unknown focus policy: {policy}"))?;

    #[cfg(desktop)]
    {
        use tauri::Manager;

        let app_data_dir = app
            .path()
            .app_data_dir()
            .map_err(|err| format!("App data directory unavailable: {err}"))?;
        state.set_settings_store(&app_data_dir);
        runtime.update_focus_policy(&state, parsed)
    }

    #[cfg(not(desktop))]
    {
        let _ = (app, runtime);
        Ok(state.apply_unknown_focus_policy(parsed))
    }
}

#[tauri::command]
fn set_history_retention_days(
    app: tauri::AppHandle,
    state: tauri::State<'_, RuntimeSnapshot>,
    days: u16,
) -> Result<settings::AppSnapshot, String> {
    if days > 365 {
        return Err(settings::SettingsError::InvalidRetentionDays(days).to_string());
    }

    #[cfg(desktop)]
    {
        use tauri::Manager;

        let app_data_dir = app
            .path()
            .app_data_dir()
            .map_err(|err| format!("App data directory unavailable: {err}"))?;
        state.set_settings_store(&app_data_dir);
        if let Some(store) = state.settings_store() {
            let mut persisted = store.load().map_err(|err| err.to_string())?;
            persisted.history_retention_days = Some(days);
            store.save(&persisted).map_err(|err| err.to_string())?;
        }
        if let Ok(mut history_store) = history::HistoryStore::open(&app_data_dir) {
            let _ = app.state::<HotkeyRuntimeHandle>().while_capture_idle(|| {
                history_store
                    .sweep_retention(days, &app_data_dir)
                    .map_err(|err| err.to_string())
            });
        }
        Ok(state.apply_history_retention_days(days))
    }

    #[cfg(not(desktop))]
    {
        let _ = app;
        Ok(state.apply_history_retention_days(days))
    }
}

fn parse_history_session_id(session_id: &str) -> Result<events::SessionId, String> {
    let session_id = session_id.trim();
    if session_id.is_empty() {
        return Err("History session id cannot be empty".to_string());
    }
    ulid::Ulid::from_string(session_id)
        .map(events::SessionId::new)
        .map_err(|_| format!("Invalid history session id: {session_id}"))
}

#[cfg(desktop)]
fn export_first_run_proof_plan_to_app_data(
    snapshot: &settings::AppSnapshot,
    app_data_dir: &Path,
    generated_at_ms: u64,
) -> Result<settings::FirstRunProofExportOutcome, FirstRunProofExportError> {
    let plan = settings::first_run_proof_plan(snapshot, generated_at_ms);
    let exports_dir = app_data_dir.join(history::EXPORTS_DIR);
    privacy_fs::ensure_private_dir(&exports_dir)?;
    let json_path = exports_dir.join("first-run-proof-plan.json");
    privacy_fs::write_private_file(&json_path, serde_json::to_string_pretty(&plan)?.as_bytes())?;

    Ok(settings::FirstRunProofExportOutcome {
        exported: true,
        json_path: Some(json_path.display().to_string()),
        item_count: plan.proof_items.len(),
    })
}

#[cfg(desktop)]
#[derive(Debug, thiserror::Error)]
enum FirstRunProofExportError {
    #[error("first-run proof export io: {0}")]
    Io(#[from] std::io::Error),
    #[error("first-run proof export json: {0}")]
    Json(#[from] serde_json::Error),
}

#[derive(Debug)]
struct RuntimeSnapshot {
    inner: Mutex<settings::AppSnapshot>,
    settings_store: Mutex<Option<settings::SettingsStore>>,
}

#[derive(Default)]
struct HotkeyRuntimeHandle {
    #[cfg(desktop)]
    inner: Mutex<Option<Arc<Mutex<HotkeyRuntime>>>>,
    #[cfg(desktop)]
    primary_shortcut: Mutex<Option<tauri_plugin_global_shortcut::Shortcut>>,
    #[cfg(desktop)]
    control_ready: std::sync::atomic::AtomicBool,
    #[cfg(desktop)]
    cleanup_override_shortcut: Mutex<Option<tauri_plugin_global_shortcut::Shortcut>>,
    /// Outcome of starting the native Right-Alt / Right-Option listener
    /// (Windows Raw Input ADR-0022; macOS CGEventTap ADR-0025); `None` until install tried.
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    native_listener: Mutex<Option<Result<(), String>>>,
    /// Retains the dedicated macOS `CFRunLoop` tap handle for the process lifetime.
    #[cfg(target_os = "macos")]
    macos_tap_handle: Mutex<Option<hotkeys::macos::RightOptionHandle>>,
}

#[cfg(desktop)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HotkeyShortcutRole {
    Primary,
    CleanupOverride,
}

#[cfg(desktop)]
impl HotkeyRuntimeHandle {
    /// Prefer the key actually registered by the runtime. A temporary macOS
    /// fallback must not overwrite the user's preferred key on disk.
    fn diagnostic_snapshot(&self, state: &RuntimeSnapshot) -> settings::AppSnapshot {
        let mut snapshot = state.snapshot();
        if let Some(active) = self.active_shortcut() {
            if let Some(option) = snapshot
                .settings
                .hotkey
                .primary_binding_options
                .iter()
                .find(|option| shortcut_from_binding(&option.id).ok() == Some(active))
            {
                snapshot
                    .settings
                    .hotkey
                    .primary_binding
                    .clone_from(&option.id);
            }
        }
        snapshot
    }

    fn report_registration(
        &self,
        state: &RuntimeSnapshot,
        compositor: hotkeys::control::CompositorHotkey,
    ) {
        let ready = self
            .control_ready
            .load(std::sync::atomic::Ordering::Acquire);
        if let Some(issue) = hotkeys::control::registration_problem(compositor, ready) {
            state.mark_hotkey_registration_failed(issue);
        } else {
            state.mark_hotkey_registered();
        }
    }

    /// Native macOS Quit can run the Metal device's C++ destructor while
    /// shortcut callbacks still own the runtime. Drop the loaded processor
    /// explicitly, without waiting for the last clone of the callback.
    #[cfg(target_os = "macos")]
    fn release_asr_on_exit(&self) {
        let runtime = self.inner.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(runtime) = runtime {
            let processor = {
                let mut guard = runtime.lock().unwrap_or_else(|e| e.into_inner());
                guard.capsule_state.preview.set_enabled(false);
                std::mem::replace(
                    &mut guard.processor,
                    Box::new(pipeline::default_runtime_pipeline(None, None)),
                )
            };
            drop(processor);
        }
    }

    fn set_runtime(&self, runtime: Arc<Mutex<HotkeyRuntime>>) {
        *self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(runtime);
    }

    fn set_primary_shortcut(&self, shortcut: tauri_plugin_global_shortcut::Shortcut) {
        *self
            .primary_shortcut
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(shortcut);
    }

    fn set_cleanup_override_shortcut(
        &self,
        shortcut: Option<tauri_plugin_global_shortcut::Shortcut>,
    ) {
        *self
            .cleanup_override_shortcut
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = shortcut;
    }

    fn active_shortcut(&self) -> Option<tauri_plugin_global_shortcut::Shortcut> {
        *self
            .primary_shortcut
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn cleanup_override_shortcut(&self) -> Option<tauri_plugin_global_shortcut::Shortcut> {
        *self
            .cleanup_override_shortcut
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn shortcut_role(
        &self,
        observed: &tauri_plugin_global_shortcut::Shortcut,
    ) -> Option<HotkeyShortcutRole> {
        if self
            .active_shortcut()
            .is_some_and(|primary| primary == *observed)
        {
            return Some(HotkeyShortcutRole::Primary);
        }
        if self
            .cleanup_override_shortcut()
            .is_some_and(|override_shortcut| override_shortcut == *observed)
        {
            return Some(HotkeyShortcutRole::CleanupOverride);
        }
        None
    }

    /// The role a Right-Alt / Right-Option press currently maps to, via the same
    /// bound shortcuts the plugin path uses, so rebinding works unchanged
    /// (Windows Raw Input ADR-0022; macOS CGEventTap ADR-0025).
    #[cfg(any(target_os = "windows", target_os = "macos", test))]
    fn right_alt_role(&self, shift: bool) -> Option<HotkeyShortcutRole> {
        use tauri_plugin_global_shortcut::{Code, Modifiers, Shortcut};

        let mods = shift.then_some(Modifiers::SHIFT);
        self.shortcut_role(&Shortcut::new(mods, Code::AltRight))
    }

    /// Register with the OS plugin, or confirm the native listener that owns
    /// this binding instead (ADR-0022).
    fn register_shortcut<R: tauri::Runtime>(
        &self,
        app: &tauri::AppHandle<R>,
        shortcut: tauri_plugin_global_shortcut::Shortcut,
    ) -> Result<(), String> {
        use tauri_plugin_global_shortcut::GlobalShortcutExt;

        if served_by_native_listener(&shortcut) {
            return self.native_listener_status();
        }
        app.global_shortcut()
            .register(shortcut)
            .map_err(|err| err.to_string())
    }

    fn unregister_shortcut<R: tauri::Runtime>(
        &self,
        app: &tauri::AppHandle<R>,
        shortcut: tauri_plugin_global_shortcut::Shortcut,
    ) -> Result<(), String> {
        use tauri_plugin_global_shortcut::GlobalShortcutExt;

        if served_by_native_listener(&shortcut) {
            return Ok(());
        }
        app.global_shortcut()
            .unregister(shortcut)
            .map_err(|err| err.to_string())
    }

    #[cfg(any(target_os = "windows", target_os = "macos"))]
    fn native_listener_status(&self) -> Result<(), String> {
        self.native_listener
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
            .unwrap_or_else(|| Err("Right-Alt listener has not started".to_string()))
    }

    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    fn native_listener_status(&self) -> Result<(), String> {
        Err("no native hotkey listener on this platform".to_string())
    }

    #[cfg(target_os = "windows")]
    fn start_right_alt_listener(
        &self,
        app: tauri::AppHandle,
        runtime: Arc<Mutex<HotkeyRuntime>>,
        started: Instant,
    ) {
        let sink = Arc::new(RightAltRuntimeSink {
            app,
            runtime,
            started,
            hold_role: Mutex::new(None),
        });
        let status =
            hotkeys::windows::spawn_right_alt_listener(sink).map_err(|err| err.to_string());
        if let Err(err) = &status {
            eprintln!("Kaydence {err}");
        }
        *self
            .native_listener
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(status);
    }

    #[cfg(target_os = "macos")]
    fn start_right_option_listener(
        &self,
        app: tauri::AppHandle,
        runtime: Arc<Mutex<HotkeyRuntime>>,
        started: Instant,
    ) {
        let sink = Arc::new(RightAltRuntimeSink {
            app,
            runtime,
            started,
            hold_role: Mutex::new(None),
        });
        let status = match hotkeys::macos::spawn_right_option_listener(sink) {
            Ok(handle) => {
                *self
                    .macos_tap_handle
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(handle);
                Ok(())
            }
            Err(err) => {
                eprintln!("{} {err}", settings::APP_NAME);
                *self
                    .macos_tap_handle
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
                Err(err.to_string())
            }
        };
        *self
            .native_listener
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(status);
    }

    fn evict_idle_asr_if_idle(&self, now: Instant) -> usize {
        let Some(runtime) = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
        else {
            return 0;
        };
        let Ok(mut guard) = runtime.try_lock() else {
            return 0;
        };
        guard.evict_idle_asr_if_idle(now)
    }

    /// Hold the same lock as the capture transition throughout destructive work.
    /// Never block the webview waiting for a final decode.
    fn while_capture_idle<T>(
        &self,
        operation: impl FnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        let busy = "Finish dictating before changing history.";
        let slot = self.inner.try_lock().map_err(|_| busy)?;
        if let Some(runtime) = slot.as_ref() {
            let active = runtime.try_lock().map_err(|_| busy)?;
            if !active.is_idle() {
                return Err(busy.to_owned());
            }
            return operation();
        }
        operation()
    }

    fn ensure_idle(&self) -> Result<(), HotkeyBindingUpdateError> {
        let Some(runtime) = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
        else {
            return Ok(());
        };

        let runtime = runtime
            .lock()
            .map_err(|_| HotkeyBindingUpdateError::RuntimePoisoned)?;
        if runtime.is_idle() {
            Ok(())
        } else {
            Err(HotkeyBindingUpdateError::CaptureActive)
        }
    }

    fn ensure_idle_for_asr_update(&self) -> Result<(), AsrRuntimeUpdateError> {
        let Some(runtime) = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
        else {
            return Ok(());
        };

        let runtime = runtime
            .lock()
            .map_err(|_| AsrRuntimeUpdateError::RuntimePoisoned)?;
        if runtime.is_idle() {
            Ok(())
        } else {
            Err(AsrRuntimeUpdateError::CaptureActive)
        }
    }

    fn apply_asr_adapter_state(
        &self,
        state: engine::LocalAsrAdapterState,
    ) -> Result<Option<engine::EngineLane>, AsrRuntimeUpdateError> {
        let Some(runtime) = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
        else {
            return Ok(None);
        };

        let mut runtime = runtime
            .lock()
            .map_err(|_| AsrRuntimeUpdateError::RuntimePoisoned)?;
        runtime.set_asr_adapter_state(state)
    }

    fn apply_cleanup_dial(&self, dial: CleanupDial) -> Result<(), CleanupDialUpdateError> {
        let Some(runtime) = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
        else {
            return Ok(());
        };

        let mut runtime = runtime
            .lock()
            .map_err(|_| CleanupDialUpdateError::RuntimePoisoned)?;
        runtime.set_default_cleanup_dial(dial)
    }

    fn apply_dictionary_pass(&self, pass: dictionary::DictionaryPass) {
        let Some(runtime) = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
        else {
            return;
        };
        if let Ok(mut guard) = runtime.lock() {
            guard.update_dictionary_pass(pass);
        };
    }

    fn apply_ephemeral_wal(&self, enabled: bool) {
        let Some(runtime) = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
        else {
            return;
        };
        if let Ok(mut guard) = runtime.lock() {
            guard.ephemeral_wal_enabled = enabled;
        };
    }

    // Persist and apply as one idle-only transition. In particular, a settings
    // click cannot relax the policy for a dictation that has already begun.
    fn update_focus_policy(
        &self,
        state: &RuntimeSnapshot,
        policy: settings::UnknownFocusPolicy,
    ) -> Result<settings::AppSnapshot, String> {
        let busy = "Finish recording before changing text delivery.";
        let slot = self.inner.try_lock().map_err(|_| busy)?;
        let mut active = slot
            .as_ref()
            .map(|rt| rt.try_lock().map_err(|_| busy))
            .transpose()?;
        if active.as_ref().is_some_and(|rt| !rt.is_idle()) {
            return Err(busy.to_owned());
        }
        let store = state.settings_store().ok_or("Settings unavailable.")?;
        let mut persisted = store.load().map_err(|_| "Could not read settings.")?;
        persisted.unknown_focus_policy = Some(policy);
        store
            .save(&persisted)
            .map_err(|_| "Could not save settings.")?;
        if let Some(rt) = &mut active {
            rt.unknown_field_policy = inject::UnknownFieldPolicy::from_focus_policy(policy);
        }
        Ok(state.apply_unknown_focus_policy(policy))
    }

    fn take_first_run_proof(&self) -> HotkeyRuntimeFirstRunProof {
        let Some(runtime) = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
        else {
            return HotkeyRuntimeFirstRunProof::default();
        };

        let proof = match runtime.lock() {
            Ok(mut runtime) => runtime.take_first_run_proof(),
            Err(_) => HotkeyRuntimeFirstRunProof::default(),
        };
        proof
    }

    fn apply_binding<R: tauri::Runtime>(
        &self,
        app: &tauri::AppHandle<R>,
        binding: &str,
    ) -> Result<String, HotkeyBindingUpdateError> {
        let binding = settings::normalize_hotkey_binding(binding)?;
        let shortcut = shortcut_from_binding(&binding)?;
        if self
            .cleanup_override_shortcut()
            .is_some_and(|override_shortcut| override_shortcut == shortcut)
        {
            return Err(HotkeyBindingUpdateError::Register(
                "primary hotkey cannot match the cleanup override chord".to_string(),
            ));
        }
        if self.active_shortcut() == Some(shortcut) {
            return Ok(binding);
        }

        self.ensure_idle()?;
        self.register_shortcut(app, shortcut)
            .map_err(HotkeyBindingUpdateError::Register)?;

        if let Some(previous) = self.active_shortcut() {
            if let Err(err) = self.unregister_shortcut(app, previous) {
                eprintln!("Kaydence old global hotkey unregister failed after rebind: {err}");
            }
        }
        self.set_primary_shortcut(shortcut);
        Ok(binding)
    }

    fn apply_mode(
        &self,
        mode: settings::HotkeyModeSetting,
        capture: settings::CaptureSettings,
    ) -> Result<(), HotkeyModeUpdateError> {
        let Some(runtime) = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
        else {
            return Ok(());
        };

        let mut runtime = runtime
            .lock()
            .map_err(|_| HotkeyModeUpdateError::RuntimePoisoned)?;
        runtime.set_hotkey_mode(mode, capture)
    }
}

impl Default for RuntimeSnapshot {
    fn default() -> Self {
        Self {
            inner: Mutex::new(settings::AppSnapshot::default()),
            settings_store: Mutex::new(None),
        }
    }
}

impl RuntimeSnapshot {
    fn snapshot(&self) -> settings::AppSnapshot {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    #[cfg(desktop)]
    fn mark_hotkey_registered(&self) {
        self.update_first_run(|first_run| {
            first_run.hotkey_registered = true;
            first_run.hotkey_registration_error = None;
        });
    }

    #[cfg(desktop)]
    fn mark_input_permission_ready(&self) {
        self.update_first_run(|first_run| {
            first_run.input_permission_ready = true;
            settings::sync_first_run_permission_requirements(first_run);
        });
    }

    #[cfg(desktop)]
    fn mark_microphone_permission_ready(&self) {
        self.update_first_run(|first_run| {
            first_run.microphone_permission_ready = true;
            settings::sync_first_run_permission_requirements(first_run);
        });
    }

    #[cfg(desktop)]
    fn mark_permission_requirement_ready(
        &self,
        requirement_id: &str,
        detail: &str,
        action: &str,
    ) -> bool {
        let mut marked = false;
        self.update_first_run(|first_run| {
            if let Some(requirement) = first_run
                .permission_requirements
                .iter_mut()
                .find(|requirement| requirement.id == requirement_id)
            {
                requirement.state = settings::FirstRunPermissionState::Ready;
                requirement.detail = detail.to_string();
                requirement.action = action.to_string();
                if requirement_id == "input_monitoring" {
                    first_run.input_permission_ready = true;
                }
                marked = true;
            }
        });
        marked
    }

    #[cfg(desktop)]
    fn mark_hotkey_registration_failed(&self, error: String) {
        self.update_first_run(|first_run| {
            first_run.hotkey_registered = false;
            first_run.hotkey_registration_error = Some(error);
        });
    }

    #[cfg(desktop)]
    fn mark_retry_delivered(&self) {
        // This could be a card from yesterday. No microphone was opened.
        self.update_first_run(|first_run| first_run.delivery_observed = true);
    }

    #[cfg(desktop)]
    fn mark_first_dictation_completed(
        &self,
    ) -> Result<settings::AppSnapshot, settings::SettingsStoreError> {
        self.mark_first_dictation_completed_at(current_unix_ms())
    }

    #[cfg(desktop)]
    fn mark_first_dictation_completed_at(
        &self,
        completed_at_ms: u64,
    ) -> Result<settings::AppSnapshot, settings::SettingsStoreError> {
        if let Some(store) = self.settings_store() {
            let mut settings = store.load()?;
            settings.first_dictation_completed = true;
            if settings.first_dictation_completed_at_ms.is_none() {
                settings.first_dictation_completed_at_ms = Some(completed_at_ms);
            }
            let setup_timing = settings::FirstRunSetupTiming::from_user_settings(&settings);
            store.save(&settings)?;
            self.update_first_run(|first_run| {
                first_run.first_dictation_completed = true;
                first_run.delivery_observed = true;
                first_run.setup_timing = setup_timing;
                first_run.microphone_permission_ready = true;
                first_run.input_permission_ready = true;
                settings::sync_first_run_permission_requirements(first_run);
            });
        } else {
            self.update_first_run(|first_run| {
                first_run.first_dictation_completed = true;
                first_run.delivery_observed = true;
                if first_run.setup_timing.completed_at_ms.is_none() {
                    first_run.setup_timing = settings::FirstRunSetupTiming::from_parts(
                        first_run.setup_timing.started_at_ms,
                        Some(completed_at_ms),
                    );
                }
                first_run.microphone_permission_ready = true;
                first_run.input_permission_ready = true;
                settings::sync_first_run_permission_requirements(first_run);
            });
        }

        Ok(self.snapshot())
    }

    #[cfg(desktop)]
    fn set_settings_store(&self, app_data_dir: &Path) {
        *self
            .settings_store
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) =
            Some(settings::SettingsStore::new(app_data_dir));
    }

    #[cfg(desktop)]
    fn apply_persisted_user_settings(&self) -> Result<(), settings::SettingsStoreError> {
        let Some(store) = self.settings_store() else {
            return Ok(());
        };
        let settings = store.load()?;
        let setup_timing = settings::FirstRunSetupTiming::from_user_settings(&settings);
        let first_dictation_completed = settings.first_dictation_completed;
        // refresh_models already resolved this selection against the current
        // registry. Replaying the raw id here could revive a retired model.
        if let Some(mode) = settings.hotkey_mode {
            self.apply_hotkey_mode(mode);
        }
        if let Some(binding) = settings.hotkey_primary_binding {
            let binding = settings::normalize_hotkey_binding(&binding)?;
            self.apply_hotkey_binding(&binding);
        }
        if let Some(dial) = settings.cleanup_default_dial {
            self.apply_cleanup_dial(dial);
        }
        if let Some(ephemeral) = settings.ephemeral_wal_enabled {
            self.apply_ephemeral_wal(ephemeral);
        }
        if let Some(policy) = settings.unknown_focus_policy {
            self.apply_unknown_focus_policy(policy);
        }
        if let Some(days) = settings.history_retention_days {
            self.apply_history_retention_days(days);
        }
        if let Some(lexicon_enabled) = settings.personal_lexicon_enabled {
            self.apply_personal_lexicon_enabled(lexicon_enabled);
        }
        self.update_first_run(|first_run| {
            first_run.setup_timing = setup_timing;
            if first_dictation_completed {
                // Completion is historical. Permission and delivery evidence
                // must come from this launch, even after a model refresh.
                first_run.first_dictation_completed = true;
            }
        });
        Ok(())
    }

    fn apply_hotkey_mode(&self, mode: settings::HotkeyModeSetting) -> settings::AppSnapshot {
        {
            let mut snapshot = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            snapshot.settings.hotkey.mode = mode;
        }
        self.snapshot()
    }

    fn apply_hotkey_binding(&self, binding: &str) -> settings::AppSnapshot {
        {
            let mut snapshot = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            snapshot.settings.hotkey.primary_binding = binding.to_string();
        }
        self.snapshot()
    }

    fn apply_cleanup_dial(&self, dial: CleanupDial) -> settings::AppSnapshot {
        {
            let mut snapshot = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            snapshot.settings.cleanup.default_dial = dial;
        }
        self.snapshot()
    }

    fn apply_ephemeral_wal(&self, enabled: bool) -> settings::AppSnapshot {
        {
            let mut snapshot = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            snapshot.settings.privacy.ephemeral_wal_enabled = enabled;
        }
        self.snapshot()
    }

    fn apply_unknown_focus_policy(
        &self,
        policy: settings::UnknownFocusPolicy,
    ) -> settings::AppSnapshot {
        {
            let mut snapshot = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            snapshot.settings.injection.unknown_focus_policy = policy;
        }
        self.snapshot()
    }

    fn apply_history_retention_days(&self, days: u16) -> settings::AppSnapshot {
        {
            let mut snapshot = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            snapshot.settings.privacy.history_retention_days = days;
        }
        self.snapshot()
    }

    #[cfg(desktop)]
    fn apply_personal_lexicon_enabled(&self, enabled: bool) -> settings::AppSnapshot {
        {
            let mut snapshot = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            snapshot.settings.privacy.personal_lexicon_enabled = enabled;
        }
        self.snapshot()
    }

    #[cfg(desktop)]
    fn set_hotkey_mode(
        &self,
        mode: settings::HotkeyModeSetting,
        app_data_dir: &Path,
        runtime: &HotkeyRuntimeHandle,
    ) -> Result<settings::AppSnapshot, SetHotkeyModeError> {
        self.set_settings_store(app_data_dir);
        let capture = self.snapshot().settings.capture;
        runtime.apply_mode(mode, capture)?;

        if let Some(store) = self.settings_store() {
            Self::persist_hotkey_mode(&store, mode)?;
        }

        Ok(self.apply_hotkey_mode(mode))
    }

    #[cfg(desktop)]
    fn persist_hotkey_mode(
        store: &settings::SettingsStore,
        mode: settings::HotkeyModeSetting,
    ) -> Result<(), settings::SettingsStoreError> {
        let mut settings = store.load()?;
        settings.hotkey_mode = Some(mode);
        store.save(&settings)
    }

    #[cfg(desktop)]
    fn set_cleanup_dial(
        &self,
        dial: CleanupDial,
        app_data_dir: &Path,
        runtime: &HotkeyRuntimeHandle,
    ) -> Result<settings::AppSnapshot, SetCleanupDialError> {
        self.set_settings_store(app_data_dir);
        runtime.apply_cleanup_dial(dial)?;

        if let Some(store) = self.settings_store() {
            Self::persist_cleanup_dial(&store, dial)?;
        }

        Ok(self.apply_cleanup_dial(dial))
    }

    #[cfg(desktop)]
    fn persist_cleanup_dial(
        store: &settings::SettingsStore,
        dial: CleanupDial,
    ) -> Result<(), settings::SettingsStoreError> {
        let mut settings = store.load()?;
        settings.cleanup_default_dial = Some(dial);
        store.save(&settings)
    }

    #[cfg(desktop)]
    fn persist_hotkey_binding(
        store: &settings::SettingsStore,
        binding: &str,
    ) -> Result<(), settings::SettingsStoreError> {
        let mut settings = store.load()?;
        settings.hotkey_primary_binding = Some(settings::normalize_hotkey_binding(binding)?);
        store.save(&settings)
    }

    #[cfg(desktop)]
    fn ensure_first_run_started_at(
        &self,
        started_at_ms: u64,
    ) -> Result<(), settings::SettingsStoreError> {
        let Some(store) = self.settings_store() else {
            return Ok(());
        };
        let mut settings = store.load()?;
        if settings.first_run_started_at_ms.is_none() && !settings.first_dictation_completed {
            settings.first_run_started_at_ms = Some(started_at_ms);
            store.save(&settings)?;
        }
        let setup_timing = settings::FirstRunSetupTiming::from_user_settings(&settings);
        self.update_first_run(|first_run| {
            first_run.setup_timing = setup_timing;
        });
        Ok(())
    }

    #[cfg(desktop)]
    fn set_hotkey_binding<R: tauri::Runtime>(
        &self,
        binding: &str,
        app: &tauri::AppHandle<R>,
        app_data_dir: &Path,
        runtime: &HotkeyRuntimeHandle,
    ) -> Result<settings::AppSnapshot, SetHotkeyBindingError> {
        self.set_settings_store(app_data_dir);
        let binding = match runtime.apply_binding(app, binding) {
            Ok(binding) => binding,
            Err(err) => {
                if runtime.active_shortcut().is_none() {
                    self.mark_hotkey_registration_failed(err.to_string());
                }
                return Err(err.into());
            }
        };

        if let Some(store) = self.settings_store() {
            Self::persist_hotkey_binding(&store, &binding)?;
        }

        runtime.report_registration(self, hotkeys::control::compositor_hotkey_status());
        Ok(self.apply_hotkey_binding(&binding))
    }

    #[cfg(all(desktop, test))]
    fn refresh_model_readiness(&self, registry_path: &Path, models_dir: &Path) {
        let selected_asr_model_id = self.snapshot().settings.first_run.selected_asr_model_id;
        self.refresh_model_readiness_for_selection(
            registry_path,
            models_dir,
            selected_asr_model_id.as_deref(),
        );
    }

    #[cfg(desktop)]
    fn refresh_model_readiness_for_selection(
        &self,
        registry_path: &Path,
        models_dir: &Path,
        selected_asr_model_id: Option<&str>,
    ) {
        let readiness = first_run_model_readiness(registry_path, models_dir, selected_asr_model_id);
        self.update_first_run(|first_run| {
            first_run.model_ready = readiness.model_ready;
            first_run.model_readiness_error = readiness.model_readiness_error;
            first_run.required_models = readiness.required_models;
            first_run.asr_candidates = readiness.asr_candidates;
            first_run.recommended_asr_model_id = readiness.recommended_asr_model_id;
            first_run.selected_asr_model_id = readiness.selected_asr_model_id;
            let asr_state = selected_asr_runtime_state(first_run, registry_path, models_dir);
            first_run.asr_runtime = first_run_asr_runtime_status(&asr_state);
        });
    }

    #[cfg(desktop)]
    fn refresh_asr_runtime_status(
        &self,
        registry_path: &Path,
        models_dir: &Path,
    ) -> settings::AppSnapshot {
        self.update_first_run(|first_run| {
            let asr_state = selected_asr_runtime_state(first_run, registry_path, models_dir);
            first_run.asr_runtime = first_run_asr_runtime_status(&asr_state);
        });
        self.snapshot()
    }

    #[cfg(desktop)]
    fn refresh_models(
        &self,
        registry_path: &Path,
        app_data_dir: &Path,
    ) -> Result<settings::AppSnapshot, settings::SettingsStoreError> {
        self.set_settings_store(app_data_dir);
        self.ensure_first_run_started_at(current_unix_ms())?;
        let selected_asr_model_id = self
            .settings_store()
            .map(|store| store.load())
            .transpose()?
            .and_then(|settings| settings.selected_asr_model_id);
        self.refresh_model_readiness_for_selection(
            registry_path,
            &app_data_dir.join("models"),
            selected_asr_model_id.as_deref(),
        );
        self.apply_persisted_user_settings()?;
        Ok(self.refresh_asr_runtime_status(registry_path, &app_data_dir.join("models")))
    }

    #[cfg(desktop)]
    fn refresh_models_from_app_data(
        &self,
        app_data_dir: &Path,
    ) -> Result<settings::AppSnapshot, settings::SettingsStoreError> {
        self.refresh_models(&models::source_tree_registry_path(), app_data_dir)
    }

    #[cfg(desktop)]
    fn install_model_artifact(
        &self,
        registry_path: &Path,
        app_data_dir: &Path,
        model_id: &str,
        source_path: &Path,
    ) -> Result<settings::AppSnapshot, InstallModelArtifactError> {
        let model_id = model_id.trim();
        if model_id.is_empty() {
            return Err(InstallModelArtifactError::EmptyModelId);
        }

        self.set_settings_store(app_data_dir);
        let registry = models::ModelRegistry::load(registry_path)?;
        let model = registry.require(model_id)?;
        model.install_artifact_from_path(source_path, &app_data_dir.join("models"))?;
        Ok(self.refresh_models(registry_path, app_data_dir)?)
    }

    #[cfg(desktop)]
    fn model_download_preflight(
        &self,
        registry_path: &Path,
        app_data_dir: &Path,
        model_id: &str,
    ) -> Result<settings::FirstRunModelDownloadPreflight, ModelDownloadPreflightError> {
        let model_id = model_id.trim();
        if model_id.is_empty() {
            return Err(ModelDownloadPreflightError::EmptyModelId);
        }

        let registry = models::ModelRegistry::load(registry_path)?;
        let model = registry.require(model_id)?;
        let snapshot_status = self.first_run_model_status_for(model_id);
        let (state, detail) = snapshot_status.unwrap_or_else(|| {
            (
                settings::FirstRunModelState::Blocked,
                "Model readiness has not been refreshed for this artifact.".to_string(),
            )
        });
        let plan = model.download_plan(&app_data_dir.join("models"));

        let (
            available,
            destination_path,
            expected_sha256,
            size_mb,
            source_count,
            sources,
            blocked_reason,
            operator_action,
            proof_requirement,
        ) = match plan {
            Ok(plan) => {
                let source_count = plan.sources.len().min(usize::from(u16::MAX)) as u16;
                (
                    true,
                    Some(plan.destination_path.display().to_string()),
                    Some(plan.sha256),
                    Some(plan.size_mb),
                    source_count,
                    plan.sources,
                    None,
                    if state == settings::FirstRunModelState::Ready {
                        "No download needed; the local artifact already verifies.".to_string()
                    } else {
                        "Fetch only through the reviewed downloader, then verify sha256 before marking ready."
                            .to_string()
                    },
                    "Download proof must record source URL, destination path, expected sha256, and post-fetch verification."
                        .to_string(),
                )
            }
            Err(err) => (
                false,
                None,
                None,
                None,
                0,
                Vec::new(),
                Some(err.to_string()),
                "Review models/registry.json and replace placeholder hashes or sources with audited artifact metadata."
                    .to_string(),
                "Do not fetch bytes until the registry can produce a validated HTTPS download plan."
                    .to_string(),
            ),
        };

        Ok(settings::FirstRunModelDownloadPreflight {
            model_id: model.id.clone(),
            task: model_task_label(model.task).to_string(),
            lane: effective_model_lane_label(model),
            runtime: model.runtime.clone(),
            file: model.file.clone(),
            state,
            detail,
            download_enabled: cfg!(all(desktop, feature = "model-download")),
            available,
            destination_path,
            expected_sha256,
            size_mb,
            source_count,
            sources,
            license: model.license.clone(),
            license_review_required: model.license_review_required,
            blocked_reason,
            operator_action,
            proof_requirement,
        })
    }

    #[cfg(desktop)]
    fn first_run_model_status_for(
        &self,
        model_id: &str,
    ) -> Option<(settings::FirstRunModelState, String)> {
        let snapshot = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let first_run = &snapshot.settings.first_run;
        first_run
            .required_models
            .iter()
            .find(|model| model.id == model_id)
            .map(|model| (model.state, model.detail.clone()))
            .or_else(|| {
                first_run
                    .asr_candidates
                    .iter()
                    .find(|model| model.id == model_id)
                    .map(|model| (model.state, model.detail.clone()))
            })
    }

    #[cfg(desktop)]
    fn mark_model_readiness_failed(&self, error: String) {
        self.update_first_run(|first_run| {
            first_run.model_ready = false;
            first_run.model_readiness_error = Some(error);
            first_run.required_models.clear();
            first_run.asr_candidates.clear();
            first_run.recommended_asr_model_id = None;
            first_run.selected_asr_model_id = None;
            first_run.asr_runtime = settings::FirstRunAsrRuntimeStatus::default();
        });
    }

    fn select_asr_model(&self, model_id: &str) -> Result<settings::AppSnapshot, SelectModelError> {
        let model_id = model_id.trim();
        if model_id.is_empty() {
            return Err(SelectModelError::EmptyModelId);
        }
        self.check_asr_candidate(model_id)?;

        if let Some(store) = self.settings_store() {
            let mut settings = store.load()?;
            settings.selected_asr_model_id = Some(model_id.to_string());
            store.save(&settings)?;
        }

        self.apply_asr_selection(model_id)
            .ok_or_else(|| SelectModelError::UnknownModel(model_id.to_string()))?;
        Ok(self.snapshot())
    }

    fn check_asr_candidate(&self, model_id: &str) -> Result<(), SelectModelError> {
        let snapshot = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let candidate = snapshot
            .settings
            .first_run
            .asr_candidates
            .iter()
            .find(|candidate| candidate.id == model_id)
            .ok_or_else(|| SelectModelError::UnknownModel(model_id.to_string()))?;
        // A repairable file can be re-imported, even in offline builds. Never
        // let an unreviewed registry entry displace a working selected model.
        if candidate.license_review_required
            || (!candidate.download_available
                && candidate.state != settings::FirstRunModelState::Ready)
        {
            return Err(SelectModelError::Unavailable(model_id.to_string()));
        }
        Ok(())
    }

    fn apply_asr_selection(&self, model_id: &str) -> Option<()> {
        let mut snapshot = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let first_run = &mut snapshot.settings.first_run;
        if !first_run
            .asr_candidates
            .iter()
            .any(|candidate| candidate.id == model_id)
        {
            return None;
        }

        first_run.selected_asr_model_id = Some(model_id.to_string());
        let mut selected_lane = None;
        for candidate in &mut first_run.asr_candidates {
            candidate.selected = candidate.id == model_id;
            if candidate.selected {
                selected_lane = candidate.lane.clone();
            }
        }
        first_run.asr_runtime =
            first_run_pending_asr_runtime_status(Some(model_id.to_string()), selected_lane);
        first_run.recompute_next_step();
        Some(())
    }

    fn settings_store(&self) -> Option<settings::SettingsStore> {
        self.settings_store
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    #[cfg(desktop)]
    fn update_first_run(&self, update: impl FnOnce(&mut settings::FirstRunStatus)) {
        let mut snapshot = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        update(&mut snapshot.settings.first_run);
        snapshot.settings.first_run.recompute_next_step();
    }

    #[cfg(desktop)]
    fn mark_asr_adapter_ready(&self, lane: engine::EngineLane) {
        self.update_first_run(|first_run| {
            let runtime = first_run
                .asr_runtime
                .runtime
                .clone()
                .unwrap_or_else(|| "local ASR".to_string());
            first_run.asr_runtime.lane = Some(engine_lane_snapshot_label(lane).to_string());
            first_run.asr_runtime.adapter_ready = true;
            first_run.asr_runtime.detail = format!(
                "Verified {runtime} adapter loaded and warmed on the {} lane.",
                engine_lane_snapshot_label(lane)
            );
            first_run.asr_runtime.proof_requirement =
                "Keep the real golden-clip transcript and lane-specific latency gate green before release."
                    .to_string();
        });
    }

    #[cfg(desktop)]
    fn mark_asr_adapter_warmup_failed(&self, error: &str) {
        self.update_first_run(|first_run| {
            first_run.asr_runtime.state = settings::FirstRunAsrRuntimeState::Blocked;
            first_run.asr_runtime.adapter_ready = false;
            first_run.asr_runtime.detail = format!("Local ASR adapter warmup failed: {error}");
            first_run.asr_runtime.proof_requirement =
                "Resolve the runtime initialization failure and rerun warmup before first dictation."
                    .to_string();
        });
    }
}

#[cfg(desktop)]
fn current_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(u128::from(u64::MAX)) as u64
}

#[derive(Debug, thiserror::Error)]
enum SelectModelError {
    #[error("ASR model id cannot be empty")]
    EmptyModelId,
    #[error("unknown ASR model id: {0}")]
    UnknownModel(String),
    #[error("ASR model {0} is unavailable. Choose a reviewed model.")]
    Unavailable(String),
    #[error("settings store: {0}")]
    SettingsStore(#[from] settings::SettingsStoreError),
}

#[derive(Debug, thiserror::Error)]
enum HotkeyModeUpdateError {
    #[error("hotkey mode cannot be changed during an active capture")]
    CaptureActive,
    #[error("hotkey runtime lock poisoned")]
    RuntimePoisoned,
}

#[cfg(desktop)]
#[derive(Debug, thiserror::Error)]
enum AsrRuntimeUpdateError {
    #[error("ASR runtime cannot be changed during an active capture")]
    CaptureActive,
    #[error("ASR runtime lock poisoned")]
    RuntimePoisoned,
    #[error("ASR warmup: {0}")]
    Warmup(#[from] pipeline::PipelineError),
}

#[derive(Debug, thiserror::Error)]
enum CleanupDialUpdateError {
    #[error("cleanup dial cannot be changed during an active capture")]
    CaptureActive,
    #[error("hotkey runtime lock poisoned")]
    RuntimePoisoned,
}

#[derive(Debug, thiserror::Error)]
enum SetHotkeyModeError {
    #[error("hotkey runtime: {0}")]
    Runtime(#[from] HotkeyModeUpdateError),
    #[error("settings store: {0}")]
    SettingsStore(#[from] settings::SettingsStoreError),
}

#[derive(Debug, thiserror::Error)]
enum SetCleanupDialError {
    #[error("cleanup dial runtime: {0}")]
    Runtime(#[from] CleanupDialUpdateError),
    #[error("settings store: {0}")]
    SettingsStore(#[from] settings::SettingsStoreError),
}

#[derive(Debug, thiserror::Error)]
enum HotkeyBindingUpdateError {
    #[error("hotkey binding cannot be changed during an active capture")]
    CaptureActive,
    #[error("hotkey runtime lock poisoned")]
    RuntimePoisoned,
    #[error("shortcut registration failed: {0}")]
    Register(String),
    #[error("settings: {0}")]
    Settings(#[from] settings::SettingsError),
}

#[derive(Debug, thiserror::Error)]
enum SetHotkeyBindingError {
    #[error("hotkey binding: {0}")]
    Runtime(#[from] HotkeyBindingUpdateError),
    #[error("settings store: {0}")]
    SettingsStore(#[from] settings::SettingsStoreError),
}

#[derive(Debug, thiserror::Error)]
enum InstallModelArtifactError {
    #[error("model id cannot be empty")]
    EmptyModelId,
    #[error("model registry: {0}")]
    ModelRegistry(#[from] models::ModelRegistryError),
    #[error("settings store: {0}")]
    SettingsStore(#[from] settings::SettingsStoreError),
}

#[derive(Debug, thiserror::Error)]
enum ModelDownloadPreflightError {
    #[error("model id cannot be empty")]
    EmptyModelId,
    #[error("model registry: {0}")]
    ModelRegistry(#[from] models::ModelRegistryError),
}

#[cfg(desktop)]
struct FirstRunModelReadiness {
    model_ready: bool,
    model_readiness_error: Option<String>,
    required_models: Vec<settings::FirstRunModelStatus>,
    asr_candidates: Vec<settings::FirstRunAsrCandidate>,
    recommended_asr_model_id: Option<String>,
    selected_asr_model_id: Option<String>,
}

#[cfg(desktop)]
fn first_run_model_readiness(
    registry_path: &Path,
    models_dir: &Path,
    selected_asr_model_id: Option<&str>,
) -> FirstRunModelReadiness {
    let registry = match models::ModelRegistry::load(registry_path) {
        Ok(registry) => registry,
        Err(err) => {
            return FirstRunModelReadiness {
                model_ready: false,
                model_readiness_error: Some(format!("Model registry unavailable: {err}")),
                required_models: Vec::new(),
                asr_candidates: Vec::new(),
                recommended_asr_model_id: None,
                selected_asr_model_id: None,
            };
        }
    };
    let platform_tag = first_run_platform_tag();
    let recommended_asr = first_run_asr_recommendation(&registry, platform_tag);
    let recommended_asr_model_id = recommended_asr.map(|model| model.id.clone());
    let selected_asr_model_id = selected_asr_model_id
        .and_then(|model_id| {
            registry.get(model_id).filter(|model| {
                model.task == models::ModelTask::Asr
                    && model.recommended
                    && !model.license_review_required
                    && !model.is_checksum_placeholder()
            })
        })
        .map(|model| model.id.clone())
        .or_else(|| recommended_asr_model_id.clone());

    let required_models = registry
        .verify_required_first_run_models(models_dir, selected_asr_model_id.as_deref())
        .into_iter()
        .map(|(model, status)| first_run_model_status(model, status, models_dir))
        .collect::<Vec<_>>();
    let asr_candidates = registry
        .recommended_for(models::ModelTask::Asr)
        .into_iter()
        .map(|model| {
            first_run_asr_candidate(
                model,
                model.verify_artifact(models_dir),
                models_dir,
                selected_asr_model_id.as_deref(),
                recommended_asr_model_id.as_deref(),
                platform_tag,
            )
        })
        .collect::<Vec<_>>();

    let model_ready = selected_asr_model_id.is_some()
        && !required_models.is_empty()
        && required_models
            .iter()
            .all(|model| model.state == settings::FirstRunModelState::Ready);
    let model_readiness_error = if selected_asr_model_id.is_none() && !asr_candidates.is_empty() {
        Some("Model registry needs verified metadata, checksums, or artifact repair".to_string())
    } else {
        model_readiness_error(&required_models)
    };

    FirstRunModelReadiness {
        model_ready,
        model_readiness_error,
        required_models,
        asr_candidates,
        recommended_asr_model_id,
        selected_asr_model_id,
    }
}

#[cfg(desktop)]
fn first_run_model_status(
    model: &models::ModelEntry,
    status: Result<models::ModelArtifactStatus, models::ModelRegistryError>,
    models_dir: &Path,
) -> settings::FirstRunModelStatus {
    let download_plan = model.download_plan(models_dir);
    let (state, detail) = match status {
        Ok(models::ModelArtifactStatus::Ready { size_bytes, .. }) => (
            settings::FirstRunModelState::Ready,
            format!("Verified artifact, {} MB on disk", bytes_to_mb(size_bytes)),
        ),
        Ok(models::ModelArtifactStatus::Missing { .. }) => match &download_plan {
            Ok(_) => (
                settings::FirstRunModelState::Missing,
                "Install the verified model file before first dictation.".to_string(),
            ),
            Err(err) => (
                settings::FirstRunModelState::Blocked,
                format!("Download unavailable: {err}"),
            ),
        },
        Err(models::ModelRegistryError::PlaceholderChecksum { .. }) => (
            settings::FirstRunModelState::Blocked,
            "Registry checksum pending".to_string(),
        ),
        Err(models::ModelRegistryError::ChecksumMismatch { quarantined_to, .. }) => (
            settings::FirstRunModelState::Blocked,
            format!(
                "Checksum mismatch; quarantined at {}",
                quarantined_to.display()
            ),
        ),
        Err(err) => (
            settings::FirstRunModelState::Blocked,
            format!("Registry error: {err}"),
        ),
    };

    settings::FirstRunModelStatus {
        id: model.id.clone(),
        task: model_task_label(model.task).to_string(),
        lane: effective_model_lane_label(model),
        runtime: model.runtime.clone(),
        file: model.file.clone(),
        state,
        detail,
        download_available: download_plan.is_ok(),
        download_size_mb: download_plan.as_ref().ok().map(|plan| plan.size_mb),
        download_source_count: download_plan
            .as_ref()
            .ok()
            .map(|plan| plan.sources.len().min(usize::from(u16::MAX)) as u16)
            .unwrap_or(0),
        license: model.license.clone(),
        license_review_required: model.license_review_required,
    }
}

#[cfg(desktop)]
fn first_run_asr_candidate(
    model: &models::ModelEntry,
    status: Result<models::ModelArtifactStatus, models::ModelRegistryError>,
    models_dir: &Path,
    selected_asr_model_id: Option<&str>,
    recommended_asr_model_id: Option<&str>,
    platform_tag: &str,
) -> settings::FirstRunAsrCandidate {
    let base = first_run_model_status(model, status, models_dir);
    let selected = selected_asr_model_id == Some(model.id.as_str());

    settings::FirstRunAsrCandidate {
        id: model.id.clone(),
        lane: effective_model_lane_label(model),
        runtime: model.runtime.clone(),
        size_mb: model.size_mb,
        min_hw: model.min_hw.clone(),
        state: base.state,
        detail: base.detail,
        download_available: base.download_available,
        download_size_mb: base.download_size_mb,
        download_source_count: base.download_source_count,
        selected,
        recommendation: (recommended_asr_model_id == Some(model.id.as_str()))
            .then(|| recommendation_reason(model, platform_tag).to_string()),
        license: model.license.clone(),
        license_review_required: model.license_review_required,
    }
}

#[cfg(desktop)]
fn model_readiness_error(models: &[settings::FirstRunModelStatus]) -> Option<String> {
    if models.is_empty() {
        return Some("No required first-run models are registered".to_string());
    }

    if models
        .iter()
        .any(|model| model.state == settings::FirstRunModelState::Blocked)
    {
        return Some(
            "Model registry needs verified metadata, checksums, or artifact repair".to_string(),
        );
    }

    None
}

#[cfg(desktop)]
fn first_run_asr_recommendation<'a>(
    registry: &'a models::ModelRegistry,
    platform_tag: &str,
) -> Option<&'a models::ModelEntry> {
    // A reviewed offline-only file is a valid fallback. No fallback may
    // bypass the same license and checksum requirements as manual selection.
    let candidates = registry
        .recommended_for(models::ModelTask::Asr)
        .into_iter()
        .filter(|model| !model.license_review_required && !model.is_checksum_placeholder())
        .collect::<Vec<_>>();
    let reviewed_candidates = candidates
        .iter()
        .copied()
        .filter(|model| model.download_plan(Path::new(".")).is_ok())
        .collect::<Vec<_>>();
    let candidates = if reviewed_candidates.is_empty() {
        candidates
    } else {
        reviewed_candidates
    };
    candidates
        .iter()
        .copied()
        .find(|model| model.default_for.iter().any(|tag| tag == platform_tag))
        .or_else(|| {
            candidates.iter().copied().find(|model| {
                model.lane.as_deref() == Some("cpu") || model.min_hw.eq_ignore_ascii_case("any")
            })
        })
        .or_else(|| candidates.first().copied())
}

#[cfg(desktop)]
fn recommendation_reason(model: &models::ModelEntry, platform_tag: &str) -> &'static str {
    if model.default_for.iter().any(|tag| tag == platform_tag) {
        "Recommended for this OS lane"
    } else if model.lane.as_deref() == Some("cpu") || model.min_hw.eq_ignore_ascii_case("any") {
        "CPU-safe first-run default"
    } else {
        "Recommended local ASR option"
    }
}

#[cfg(desktop)]
fn first_run_platform_tag() -> &'static str {
    if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(target_os = "windows") {
        "windows"
    } else if cfg!(target_os = "linux") {
        "linux"
    } else {
        "desktop"
    }
}

#[cfg(desktop)]
fn bytes_to_mb(size_bytes: u64) -> u64 {
    size_bytes.div_ceil(1024 * 1024)
}

#[cfg(desktop)]
fn model_task_label(task: models::ModelTask) -> &'static str {
    match task {
        models::ModelTask::Asr => "ASR",
        models::ModelTask::Vad => "VAD",
        models::ModelTask::Cleanup => "Cleanup",
        models::ModelTask::Prediction => "Prediction",
    }
}

#[cfg(desktop)]
const PRIVATE_STORAGE_WARNING: &str = "Recording stopped. Check local storage before dictating again. Private audio cleanup could not be guaranteed.";

#[cfg(desktop)]
struct HotkeyRuntime {
    practice: Option<practice::Practice>,
    input_menu: audio::inputs::Menu,
    capture_timer: Option<capture_timer::CaptureTimer>,
    coordinator: hotkeys::CaptureCoordinator,
    recorder: audio::WalCaptureRuntime,
    history: history::HistoryStore,
    target_resolver: Box<dyn profiles::ResolveSessionTarget + Send>,
    active_target: Option<profiles::SessionTarget>,
    capture_window: inject::CaptureWindow,
    secure_session: Option<events::SessionId>,
    processor: Box<dyn pipeline::CaptureProcessor + Send>,
    // None means personalization was disabled. Keep the latest enabled
    // snapshot across ASR swaps, including any edits since startup.
    dictionary_pass: Option<dictionary::DictionaryPass>,
    injector: Box<dyn inject::TextInjector + Send>,
    unknown_field_policy: inject::UnknownFieldPolicy,
    prefer_clipboard: bool,
    ephemeral_wal_enabled: bool,
    capsule_state: Arc<CapsuleStateStore>,
    default_cleanup_dial: CleanupDial,
    active_shortcut_role: Option<HotkeyShortcutRole>,
    capture_cleanup_override: Option<CleanupDial>,
    microphone_permission_ready_pending: bool,
    first_dictation_completion_pending: bool,
}

#[cfg(desktop)]
#[derive(Debug, thiserror::Error)]
enum HotkeyRuntimeError {
    #[error("could not protect recording from recovery")]
    PrivateStorage,
    #[error("recording safety timer unavailable")]
    SafetyTimer,
    #[error("audio: {0}")]
    Audio(#[from] audio::CaptureRuntimeError),
    #[error("history: {0}")]
    History(#[from] history::HistoryError),
    #[error("pipeline: {0}")]
    Pipeline(#[from] pipeline::PipelineError),
}

#[cfg(desktop)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct HotkeyRuntimeFirstRunProof {
    microphone_permission_ready: bool,
    first_dictation_completed: bool,
}

#[cfg(desktop)]
type HotkeyStep = (Option<u64>, HotkeyRuntimeFirstRunProof);

#[cfg(desktop)]
impl HotkeyRuntime {
    fn new(
        app_data_dir: impl Into<PathBuf>,
        settings: &settings::AppSettings,
        capsule_state: Arc<CapsuleStateStore>,
    ) -> Result<Self, HotkeyRuntimeError> {
        let app_data_dir = app_data_dir.into();
        let recorder = audio::WalCaptureRuntime::new(app_data_dir.clone());
        let history = history::HistoryStore::open(&app_data_dir)?;
        let asr_state = selected_asr_runtime_state(
            &settings.first_run,
            &models::source_tree_registry_path(),
            &app_data_dir.join("models"),
        );
        let rules = settings::SettingsStore::new(&app_data_dir)
            .load()
            .map(|file| file.app_cleanup_rules)
            .unwrap_or_default();
        let mut runtime = Self::with_recorder(
            recorder,
            history,
            Box::new(profiles::SessionTargetResolver::new(
                profiles::PlatformFrontmostAppDetector::default(),
                cleanup_profiles(&rules),
            )),
            Box::new(pipeline::default_runtime_pipeline_with_asr(asr_state)),
            Box::new(inject::platform_injector()),
        );
        if settings.privacy.personal_lexicon_enabled {
            let pass = lexicon::PersonalLexiconStore::new(&app_data_dir)
                .to_dictionary_pass()
                .unwrap_or_default();
            runtime.update_dictionary_pass(pass);
        } else {
            runtime.dictionary_pass = None;
        }
        runtime.coordinator =
            hotkey_coordinator_from_settings(settings.hotkey.mode, settings.capture);
        runtime.default_cleanup_dial = settings.cleanup.default_dial;
        runtime.unknown_field_policy =
            inject::UnknownFieldPolicy::from_focus_policy(settings.injection.unknown_focus_policy);
        runtime.prefer_clipboard = settings.injection.prefer_clipboard_fallback;
        runtime.ephemeral_wal_enabled = settings.privacy.ephemeral_wal_enabled;
        runtime.capsule_state = capsule_state;
        Ok(runtime)
    }

    #[cfg(test)]
    fn new_wal_only(app_data_dir: impl Into<PathBuf>) -> Result<Self, HotkeyRuntimeError> {
        let app_data_dir = app_data_dir.into();
        let recorder = audio::WalCaptureRuntime::new_wal_only(app_data_dir.clone());
        let history = history::HistoryStore::open(&app_data_dir)?;
        // Inert OS seams: a unit test must never read the live desktop's focus or
        // type into whatever window the developer has focused (the Linux
        // injector is real since ADR-0023). Tests that exercise delivery opt in
        // with `with_target_resolver` / `with_injector` fakes.
        Ok(Self::with_recorder(
            recorder,
            history,
            Box::new(profiles::SessionTargetResolver::new(
                profiles::StaticFrontmostAppDetector::unknown(),
                profiles::ProfileStore::default(),
            )),
            Box::new(pipeline::default_runtime_pipeline_with_asr(
                engine::LocalAsrAdapterState::Pending {
                    selected_model_id: None,
                    lane: engine::EngineLane::LocalCpu,
                },
            )),
            Box::new(inject::UnimplementedInjector { platform: "test" }),
        ))
    }

    fn with_recorder(
        recorder: audio::WalCaptureRuntime,
        history: history::HistoryStore,
        target_resolver: Box<dyn profiles::ResolveSessionTarget + Send>,
        processor: Box<dyn pipeline::CaptureProcessor + Send>,
        injector: Box<dyn inject::TextInjector + Send>,
    ) -> Self {
        Self {
            coordinator: hotkeys::CaptureCoordinator::new(
                hotkeys::HotkeyMode::PushToTalk,
                hotkeys::CaptureConfig::default(),
            ),
            recorder,
            practice: None,
            input_menu: audio::inputs::Menu::default(),
            capture_timer: None,
            history,
            target_resolver,
            active_target: None,
            capture_window: inject::CaptureWindow::default(),
            secure_session: None,
            processor,
            dictionary_pass: Some(dictionary::DictionaryPass::default()),
            injector,
            unknown_field_policy: inject::UnknownFieldPolicy::default(),
            prefer_clipboard: false,
            ephemeral_wal_enabled: true,
            capsule_state: Arc::new(CapsuleStateStore::default()),
            default_cleanup_dial: CleanupDial::Light,
            active_shortcut_role: None,
            capture_cleanup_override: None,
            microphone_permission_ready_pending: false,
            first_dictation_completion_pending: false,
        }
    }

    #[cfg(test)]
    fn with_target_resolver(
        mut self,
        target_resolver: Box<dyn profiles::ResolveSessionTarget + Send>,
    ) -> Self {
        self.target_resolver = target_resolver;
        self
    }

    #[cfg(test)]
    fn with_processor(mut self, processor: Box<dyn pipeline::CaptureProcessor + Send>) -> Self {
        self.processor = processor;
        self
    }

    #[cfg(test)]
    fn with_injector(mut self, injector: Box<dyn inject::TextInjector + Send>) -> Self {
        self.injector = injector;
        self
    }

    fn set_hotkey_mode(
        &mut self,
        mode: settings::HotkeyModeSetting,
        capture: settings::CaptureSettings,
    ) -> Result<(), HotkeyModeUpdateError> {
        if !self.is_idle() {
            return Err(HotkeyModeUpdateError::CaptureActive);
        }
        self.coordinator = hotkey_coordinator_from_settings(mode, capture);
        Ok(())
    }

    fn set_default_cleanup_dial(
        &mut self,
        dial: CleanupDial,
    ) -> Result<(), CleanupDialUpdateError> {
        if !self.is_idle() {
            return Err(CleanupDialUpdateError::CaptureActive);
        }
        self.default_cleanup_dial = dial;
        Ok(())
    }

    fn update_dictionary_pass(&mut self, pass: dictionary::DictionaryPass) {
        if let Some(current) = &mut self.dictionary_pass {
            self.processor.set_dictionary_pass(pass.clone());
            *current = pass;
        }
    }

    fn set_asr_adapter_state(
        &mut self,
        state: engine::LocalAsrAdapterState,
    ) -> Result<Option<engine::EngineLane>, AsrRuntimeUpdateError> {
        if !self.is_idle() {
            return Err(AsrRuntimeUpdateError::CaptureActive);
        }
        self.replace_asr_processor(Box::new(pipeline::default_runtime_pipeline_with_asr(state)))
    }

    fn replace_asr_processor(
        &mut self,
        mut processor: Box<dyn pipeline::CaptureProcessor + Send>,
    ) -> Result<Option<engine::EngineLane>, AsrRuntimeUpdateError> {
        if let Some(pass) = &self.dictionary_pass {
            processor.set_dictionary_pass(pass.clone());
        }
        let warmup_started = Instant::now();
        let warmed_lane = processor.warm_up()?;
        if let Some(lane) = warmed_lane {
            println!(
                "Kaydence ASR replacement warmed: lane={} elapsed_ms={}",
                engine_lane_snapshot_label(lane),
                elapsed_ms(warmup_started)
            );
        }
        self.capsule_state.preview.set_enabled(false);
        self.processor = processor;
        Ok(warmed_lane)
    }

    fn warm_up_asr(&mut self) -> Result<Option<engine::EngineLane>, pipeline::PipelineError> {
        self.processor.warm_up()
    }

    fn is_idle(&self) -> bool {
        self.practice.is_none() && self.coordinator.state() == hotkeys::CaptureState::Idle
    }

    fn evict_idle_asr_if_idle(&mut self, now: Instant) -> usize {
        if !self.is_idle() {
            return 0;
        }
        self.processor.evict_if_idle(now)
    }

    #[cfg(test)]
    fn take_first_dictation_completion(&mut self) -> bool {
        let completed = self.first_dictation_completion_pending;
        self.first_dictation_completion_pending = false;
        completed
    }

    fn take_first_run_proof(&mut self) -> HotkeyRuntimeFirstRunProof {
        let proof = HotkeyRuntimeFirstRunProof {
            microphone_permission_ready: self.microphone_permission_ready_pending,
            first_dictation_completed: self.first_dictation_completion_pending,
        };
        self.microphone_permission_ready_pending = false;
        self.first_dictation_completion_pending = false;
        proof
    }

    fn handle_signal(
        &mut self,
        signal: hotkeys::Signal,
    ) -> Result<Option<u64>, HotkeyRuntimeError> {
        self.handle_shortcut_signal(HotkeyShortcutRole::Primary, signal)
    }

    fn effective_cleanup_dial(&self, target: &profiles::SessionTarget) -> CleanupDial {
        let target_default = if target.profile.user_edited {
            target.profile.cleanup_dial
        } else {
            self.default_cleanup_dial
        };
        self.capture_cleanup_override.unwrap_or(target_default)
    }

    fn focused_field_is_secure(&self) -> bool {
        matches!(
            inject::decide_secure(self.injector.focused_field(), self.unknown_field_policy),
            inject::PolicyDecision::Refuse(events::HoldReason::SecureField)
        )
    }

    // Called only after the preview grant has been released. A late failure
    // must never stop a different recording that has already started.
    fn abort_private_capture(&mut self, id: events::SessionId) -> bool {
        if self.recorder.active_session_id() != Some(id) {
            return false;
        }
        self.capsule_state.preview.stop();
        if let Some(timer) = &self.capture_timer {
            timer.cancel();
        }
        let _ = self.recorder.discard_capture(0);
        self.retire_secure_recording(id);
        self.coordinator.reset();
        self.active_target = None;
        self.capture_window = inject::CaptureWindow::default();
        self.secure_session = None;
        self.active_shortcut_role = None;
        self.capture_cleanup_override = None;
        self.capsule_state.set_snapshot(CapsuleStateSnapshot {
            state: "error".into(),
            reason: Some(PRIVATE_STORAGE_WARNING.into()),
            ..Default::default()
        });
        true
    }

    fn protect_at_stop(&mut self, at_ms: u64) -> Result<(), HotkeyRuntimeError> {
        if let Some(id) = self.recorder.active_session_id() {
            if self.secure_session != Some(id) && self.focused_field_is_secure() {
                self.secure_session = Some(id);
                if !protect_active_recording(self.recorder.sessions_dir(), id) {
                    let _ = self.recorder.discard_capture(at_ms);
                    return Err(HotkeyRuntimeError::PrivateStorage);
                }
            }
        }
        Ok(())
    }

    fn retire_secure_recording(&mut self, id: events::SessionId) {
        if !retire_recording(self.recorder.sessions_dir(), id, erase_recording) {
            eprintln!("Secure recording cleanup pending for {id:?}");
        }
        if self.history.delete_session(id).is_err() {
            eprintln!("Empty session cleanup pending for {id:?}");
        }
    }

    fn handle_shortcut_signal(
        &mut self,
        role: HotkeyShortcutRole,
        signal: hotkeys::Signal,
    ) -> Result<Option<u64>, HotkeyRuntimeError> {
        let starting = self.is_idle() && matches!(signal, hotkeys::Signal::Press { .. });
        let active = self.recorder.active_session_id();
        let result = self.step_shortcut(role, signal);
        if let Err(error) = &result {
            // finalize_capture takes the writer before a fallible drain/sync.
            // The session identity must survive that failure.
            let preview_refusal = self
                .capsule_state
                .preview
                .stop()
                .0
                .filter(|id| Some(*id) == active);
            if let Some(id) = self.secure_session.take().or(preview_refusal).or_else(|| {
                active.filter(|_| {
                    matches!(error, HotkeyRuntimeError::Audio(_)) && self.focused_field_is_secure()
                })
            }) {
                self.retire_secure_recording(id);
            }
            self.coordinator.reset();
            self.active_target = None;
            self.capture_window = inject::CaptureWindow::default();
            self.active_shortcut_role = None;
            self.capture_cleanup_override = None;
            if let Some(timer) = &self.capture_timer {
                timer.cancel();
            }
            // Backend errors can include local file paths and device names.
            let message = match error {
                HotkeyRuntimeError::PrivateStorage => PRIVATE_STORAGE_WARNING,
                HotkeyRuntimeError::Audio(audio::CaptureRuntimeError::SelectedInputUnavailable) => {
                    "Selected input unavailable. Reconnect it or choose another microphone."
                }
                HotkeyRuntimeError::History(_) => {
                    "Could not save recording history. Check local storage."
                }
                HotkeyRuntimeError::SafetyTimer => {
                    "Recording stopped. Restart the app to try again."
                }
                _ if starting => "Could not start recording. Check microphone access and storage.",
                _ => "Could not finish recording. Check History after restarting.",
            };
            self.capsule_state.set_snapshot(CapsuleStateSnapshot {
                state: "error".into(),
                reason: Some(message.into()),
                ..Default::default()
            });
        }
        result
    }

    fn step_shortcut(
        &mut self,
        role: HotkeyShortcutRole,
        signal: hotkeys::Signal,
    ) -> Result<Option<u64>, HotkeyRuntimeError> {
        if self.practice.is_some() || !self.should_accept_shortcut_signal(role, signal) {
            return Ok(None);
        }

        let starts_new_capture = matches!(self.coordinator.state(), hotkeys::CaptureState::Idle)
            && matches!(signal, hotkeys::Signal::Press { .. });
        if starts_new_capture {
            self.active_shortcut_role = Some(role);
            self.capture_cleanup_override = match role {
                HotkeyShortcutRole::Primary => None,
                HotkeyShortcutRole::CleanupOverride => Some(CleanupDial::Raw),
            };
        }

        let was_finalizing = matches!(
            self.coordinator.state(),
            hotkeys::CaptureState::Finalizing { .. }
        );
        let at_ms = signal_at_ms(signal);
        let was_capturing = matches!(
            self.coordinator.state(),
            hotkeys::CaptureState::Capturing { .. }
        );
        let action = self.coordinator.step(signal);
        if !matches!(
            self.coordinator.state(),
            hotkeys::CaptureState::Capturing { .. }
        ) {
            // Schedule closure before waiting for the preview grant or any
            // focus probe. A late tick cannot extend the admitted audio.
            match self.coordinator.state() {
                hotkeys::CaptureState::Finalizing {
                    started_ms,
                    ends_ms,
                } if was_capturing => {
                    if let Some(cutoff) = self.recorder.input_cutoff() {
                        if let Some(timer) = &self.capture_timer {
                            let limit = started_ms
                                .saturating_add(hotkeys::control::CONTROL_CAPTURE_LIMIT_MS);
                            timer.end_tail(ends_ms.min(limit), cutoff);
                        } else {
                            cutoff.close();
                        }
                    }
                }
                hotkeys::CaptureState::Idle => {
                    self.recorder.close_input();
                    if let Some(timer) = &self.capture_timer {
                        timer.cancel();
                    }
                }
                _ => {}
            }
            // Revoke drafts before the tail, discard or any fallible finalization.
            let (refusal, storage_failed) = self.capsule_state.preview.stop();
            if let Some(id) = refusal {
                if self.recorder.active_session_id() == Some(id) {
                    self.secure_session = Some(id);
                    if storage_failed {
                        let _ = self.recorder.discard_capture(at_ms);
                        return Err(HotkeyRuntimeError::PrivateStorage);
                    }
                }
            }
            if was_capturing {
                // Switching back while identifying a field or decoding must
                // not revive auto-delivery.
                self.capture_window.observe();
                self.protect_at_stop(at_ms)?;
            }
        }

        match action {
            hotkeys::Action::None => {}
            hotkeys::Action::StartCapture => {
                // Preserve the key-down window across microphone setup, focus
                // probes, recognition, storage and each native send.
                self.capture_window = inject::CaptureWindow::new(self.injector.capture_window());
                let id = self.recorder.start_capture(at_ms)?;
                if self
                    .capture_timer
                    .as_ref()
                    .is_some_and(|timer| !timer.arm(id, at_ms, self.recorder.input_cutoff()))
                {
                    let _ = self.recorder.discard_capture(at_ms);
                    return Err(HotkeyRuntimeError::SafetyTimer);
                }
                let target = self.target_resolver.resolve_session_target();
                // Probe after the microphone starts. A secure start is sticky
                // even if focus becomes editable while the user is speaking.
                let field = self.capsule_state.preview.arm(
                    id,
                    &target,
                    &self.capture_window,
                    self.recorder.sessions_dir(),
                    self.injector.as_ref(),
                );
                if matches!(
                    inject::decide_secure(field, self.unknown_field_policy),
                    inject::PolicyDecision::Refuse(events::HoldReason::SecureField)
                ) {
                    self.secure_session = Some(id);
                    if !protect_active_recording(self.recorder.sessions_dir(), id) {
                        let _ = self.recorder.discard_capture(at_ms);
                        return Err(HotkeyRuntimeError::PrivateStorage);
                    }
                } else {
                    let started = events::SessionEvent::Started {
                        id,
                        target_app: target.app.clone(),
                        at_ms,
                    };
                    if let Err(err) = self.history.record_event(&started) {
                        let _ = self.recorder.discard_capture(at_ms);
                        return Err(err.into());
                    }
                }
                self.active_target = Some(target);
                self.capsule_state.set_snapshot(CapsuleStateSnapshot {
                    state: "listening".to_string(),
                    text: None,
                    raw_text: None,
                    reason: None,
                    rms: None,
                    latency_ms: None,
                    expires_at_ms: None,
                    utterance_id: Some(id.0.to_string()),
                });
                println!("Kaydence capture started: id={id:?}");
            }
            hotkeys::Action::FinalizeCapture => {
                let finalize_started = Instant::now();
                let mic_fault = self.recorder.active_mic_fault();
                self.protect_at_stop(at_ms)?;
                let mut summary = self.recorder.finalize_capture(at_ms)?;
                if self.secure_session == Some(summary.id)
                    && matches!(summary.wal_path.try_exists(), Ok(false))
                {
                    // A markerless protected capture has its original open
                    // handle but a different name. Never persist this path.
                    summary.wal_path.set_extension("erase");
                }
                if summary.samples_written > 0 {
                    self.microphone_permission_ready_pending = true;
                }
                let bound_target = self.active_target.take();
                let window = std::mem::take(&mut self.capture_window);
                if let Some(target) = &bound_target {
                    let cleanup_dial = self.effective_cleanup_dial(target);
                    self.processor.set_cleanup_dial(cleanup_dial);
                }

                self.capsule_state.set_snapshot(CapsuleStateSnapshot {
                    state: "processing".to_string(),
                    text: None,
                    raw_text: None,
                    reason: None,
                    rms: None,
                    latency_ms: None,
                    expires_at_ms: None,
                    utterance_id: Some(summary.id.0.to_string()),
                });

                let events = if mic_fault
                    || self.recorder.last_mic_fault()
                    || summary.dropped_input_samples > 0
                {
                    vec![
                        summary.audio_persisted_event(),
                        events::SessionEvent::Failed {
                            id: summary.id,
                            stage: events::Stage::Capture,
                            error: "Microphone interrupted or samples lost.".into(),
                        },
                    ]
                } else {
                    self.processor
                        .process_capture(&summary)
                        .unwrap_or_else(|_| {
                            vec![
                                summary.audio_persisted_event(),
                                events::SessionEvent::Failed {
                                    id: summary.id,
                                    stage: events::Stage::Recognize,
                                    error: "Could not transcribe this recording.".into(),
                                },
                            ]
                        })
                };
                let committed = pipeline::committed_text(&events);
                let raw_text_combined = raw_text_from_events(&events);
                let latency_ms = elapsed_ms(finalize_started);

                // Pre-persist Secure-Field Gate (D9): check focused field security
                // BEFORE persisting transcript events to SQLite! If a password or
                // Secure Event Input field is active, immediately zeroize & unlink
                // the WAL file, remove the empty `Started` row from SQLite, and
                // place the utterance in the 15-second transient in-memory buffer.
                let is_secure_refusal = self.secure_session.take() == Some(summary.id)
                    || self.focused_field_is_secure();

                // The field can change within one application between this
                // probe and injection. Wait for both verdicts before storing
                // transcript events, even temporarily, in SQLite.
                let mut uncertain_delivery = false;
                let mut unverified_focus = false;
                let injection_event =
                    committed
                        .as_ref()
                        .filter(|_| !is_secure_refusal)
                        .map(|committed| match &bound_target {
                            Some(bound) => {
                                let current = self.target_resolver.resolve_session_target();
                                match inject::verify_focus_binding(
                                    &focus_target(bound),
                                    &focus_target(&current),
                                )
                                .and_then(|()| {
                                    window
                                        .observe()
                                        .then_some(())
                                        .ok_or(events::HoldReason::FocusChanged)
                                }) {
                                    Ok(()) => {
                                        self.injector
                                            .bind_destination(Some(&bound.app), &window.original);
                                        let attempt = inject::delivery_attempt(
                                            self.injector.as_mut(),
                                            committed.id,
                                            &committed.text,
                                            self.unknown_field_policy,
                                            self.prefer_clipboard,
                                        );
                                        uncertain_delivery = attempt.uncertain;
                                        unverified_focus = !attempt.verified;
                                        attempt.event
                                    }
                                    Err(reason) => events::SessionEvent::Held {
                                        id: committed.id,
                                        reason,
                                    },
                                }
                            }
                            None => events::SessionEvent::Held {
                                id: committed.id,
                                reason: events::HoldReason::FocusChanged,
                            },
                        });
                // A focus change bypasses the injector. Check the new field
                // before choosing ordinary Held recovery for that branch.
                let changed_to_secure = matches!(
                    &injection_event,
                    Some(events::SessionEvent::Held {
                        reason: events::HoldReason::FocusChanged,
                        ..
                    })
                ) && self.focused_field_is_secure();
                if is_secure_refusal
                    || changed_to_secure
                    || matches!(
                        &injection_event,
                        Some(events::SessionEvent::Held {
                            reason: events::HoldReason::SecureField,
                            ..
                        })
                    )
                {
                    self.retire_secure_recording(summary.id);
                    if let Some(committed) = committed {
                        let now_ms = current_unix_ms();
                        let expires_at_ms = now_ms.saturating_add(SECURE_REFUSAL_TTL_MS);
                        // A secure transition can interrupt typing partway
                        // through. Explicit Keep may then offer only Copy.
                        let retry_target = bound_target
                            .as_ref()
                            .filter(|_| !uncertain_delivery && window.original.available());
                        if retry_target.is_some() {
                            self.capsule_state
                                .remember_window(&committed.id.0.to_string(), &window.original);
                        }
                        self.capsule_state
                            .record_transient_refusal(HeldUtteranceDto {
                                id: committed.id.0.to_string(),
                                text: committed.text,
                                raw_text: raw_text_combined,
                                reason: if uncertain_delivery {
                                    "delivery_unconfirmed"
                                } else {
                                    "secure_field"
                                }
                                .to_string(),
                                status: "refused".to_string(),
                                created_at_ms: now_ms,
                                expires_at_ms: Some(expires_at_ms),
                                transient_only: true,
                                target_app: retry_target
                                    .filter(|t| t.app.id != profiles::UNKNOWN_APP_ID)
                                    .map(|t| t.app.name.clone()),
                                target_identity: retry_target.map(|t| t.app.clone()),
                            });
                    } else {
                        self.capsule_state.set_snapshot(CapsuleStateSnapshot {
                            state: "refused".to_string(),
                            text: None,
                            raw_text: None,
                            reason: Some("secure_field".to_string()),
                            rms: None,
                            latency_ms: Some(latency_ms),
                            expires_at_ms: None,
                            utterance_id: None,
                        });
                    }
                    self.active_shortcut_role = None;
                    self.capture_cleanup_override = None;
                    return Ok(None);
                }

                // The OS may have accepted the words before SQLite failed.
                // Preserve Sent and D9 even when no audio_path was recorded.
                let completed_dictation = matches!(
                    &injection_event,
                    Some(events::SessionEvent::Injected { .. })
                );
                let transcript = self.history.record_events(&events);
                if let (Err(_), Some(event @ events::SessionEvent::Injected { .. })) =
                    (&transcript, &injection_event)
                {
                    let _ = self.history.record_event(event);
                }
                let cleanup_reason = match transcript.and_then(|()| match &injection_event {
                    Some(event) => record_injection_outcome(
                        &mut self.history,
                        event,
                        self.ephemeral_wal_enabled,
                    ),
                    None => Ok(None),
                }) {
                    Ok(reason) => reason,
                    Err(_) if completed_dictation => {
                        let mut warning = "Sent. Could not save complete history.".to_owned();
                        if self.ephemeral_wal_enabled {
                            if retire_recording(
                                self.recorder.sessions_dir(),
                                summary.id,
                                erase_recording,
                            ) {
                                let _ = self.history.clear_session_audio_path(summary.id);
                            } else {
                                warning.push_str(" Recording cleanup pending.");
                            }
                        }
                        Some(warning)
                    }
                    Err(error) => return Err(error.into()),
                };
                if let Some(event) = injection_event {
                    if completed_dictation {
                        self.first_dictation_completion_pending = true;
                        self.capsule_state.set_snapshot(CapsuleStateSnapshot {
                            state: "delivered".to_string(),
                            text: committed.as_ref().map(|c| c.text.clone()),
                            raw_text: (!raw_text_combined.is_empty()).then_some(raw_text_combined),
                            reason: if unverified_focus {
                                let app = bound_target
                                    .as_ref()
                                    .map(|t| t.app.name.as_str())
                                    .unwrap_or("");
                                let label: String = app
                                    .chars()
                                    .filter(|c| {
                                        c.is_alphanumeric() || matches!(*c, ' ' | '-' | '.' | '_')
                                    })
                                    .take(30)
                                    .collect();
                                let label = if label.trim().is_empty() {
                                    "app"
                                } else {
                                    label.trim()
                                };
                                let mut warning =
                                    format!("Sent to {label} · Field unverified. Check the text.");
                                if let Some(reason) = cleanup_reason {
                                    warning.push(' ');
                                    warning.push_str(reason.trim_start_matches("Sent. "));
                                }
                                Some(warning)
                            } else {
                                cleanup_reason
                            },
                            rms: None,
                            latency_ms: Some(latency_ms),
                            expires_at_ms: None,
                            utterance_id: Some(summary.id.0.to_string()),
                        });
                    } else if let events::SessionEvent::Held { reason, .. } = &event {
                        if !uncertain_delivery {
                            self.capsule_state
                                .remember_window(&summary.id.0.to_string(), &window.original);
                        }
                        let reason_str = match reason {
                            events::HoldReason::SecureField => "secure_field",
                            events::HoldReason::NoTarget => "no_focus",
                            events::HoldReason::FocusChanged => "focus_changed",
                        };
                        self.capsule_state.set_snapshot(CapsuleStateSnapshot {
                            state: "held".to_string(),
                            text: committed.as_ref().map(|c| c.text.clone()),
                            raw_text: (!raw_text_combined.is_empty()).then_some(raw_text_combined),
                            reason: Some(reason_str.to_string()),
                            rms: None,
                            latency_ms: Some(latency_ms),
                            expires_at_ms: None,
                            utterance_id: Some(summary.id.0.to_string()),
                        });
                    } else if let events::SessionEvent::Failed { error, .. } = &event {
                        self.capsule_state.set_snapshot(CapsuleStateSnapshot {
                            state: "error".to_string(),
                            text: committed.as_ref().map(|c| c.text.clone()),
                            raw_text: (!raw_text_combined.is_empty()).then_some(raw_text_combined),
                            reason: Some(diagnostics::scrub_sensitive_text(error)),
                            rms: None,
                            latency_ms: Some(latency_ms),
                            expires_at_ms: None,
                            utterance_id: Some(summary.id.0.to_string()),
                        });
                    }
                    println!("Kaydence injection outcome: event={event:?}");
                } else if events
                    .iter()
                    .any(|e| matches!(e, events::SessionEvent::Failed { .. }))
                {
                    self.capsule_state.set_snapshot(CapsuleStateSnapshot {
                        state: "error".into(),
                        reason: Some(
                            if events.iter().any(|e| {
                                matches!(
                                    e,
                                    events::SessionEvent::Failed {
                                        stage: events::Stage::Vad,
                                        ..
                                    }
                                )
                            }) {
                                "Speech unclear. Nothing inserted. Check History."
                            } else if events.iter().any(|e| {
                                matches!(
                                    e,
                                    events::SessionEvent::Failed {
                                        stage: events::Stage::Capture,
                                        ..
                                    }
                                )
                            }) {
                                "Microphone interrupted. Nothing inserted. Check History."
                            } else {
                                "Transcription incomplete. Nothing inserted. Check History."
                            }
                            .into(),
                        ),
                        ..Default::default()
                    });
                } else {
                    self.capsule_state
                        .set_snapshot(CapsuleStateSnapshot::default());
                }
                println!(
                    "Kaydence capture processed: id={:?} events={} samples={} started_ms={} finalized_ms={}",
                    summary.id,
                    events.len(),
                    summary.samples_written,
                    summary.started_ms,
                    summary.finalized_ms
                );
                self.active_shortcut_role = None;
                self.capture_cleanup_override = None;
            }
            hotkeys::Action::DiscardCapture => {
                let discarded = self.recorder.discard_capture(at_ms)?;
                if self.secure_session.take() == Some(discarded.id) {
                    self.retire_secure_recording(discarded.id);
                }
                self.active_target = None;
                self.capture_window = inject::CaptureWindow::default();
                self.active_shortcut_role = None;
                self.capture_cleanup_override = None;
                self.history.delete_session(discarded.id)?;
                self.capsule_state
                    .set_snapshot(CapsuleStateSnapshot::default());
                println!(
                    "Kaydence capture discarded: id={:?} path={} started_ms={} discarded_ms={} removed={}",
                    discarded.id,
                    discarded.wal_path.display(),
                    discarded.started_ms,
                    discarded.discarded_ms,
                    discarded.removed
                );
            }
        }

        if !was_finalizing {
            if let hotkeys::CaptureState::Finalizing { ends_ms, .. } = self.coordinator.state() {
                self.capsule_state.set_control_status_label("finalizing");
                return Ok(Some(ends_ms));
            }
        }
        Ok(None)
    }

    /// Step 2 of `dispatch_hotkey_signal`, under the runtime lock: apply one
    /// hotkey edge from any source (plugin, Windows Right-Alt listener, Wayland
    /// control socket) and collect what the caller must do after releasing the
    /// lock: the tail-tick wake time and the first-run proof.
    fn apply_hotkey_signal(
        &mut self,
        role: HotkeyShortcutRole,
        signal: hotkeys::Signal,
    ) -> HotkeyStep {
        match self.handle_shortcut_signal(role, signal) {
            Ok(tail_wake_ms) => (tail_wake_ms, self.take_first_run_proof()),
            Err(_) => (None, self.take_first_run_proof()),
        }
    }

    fn stop_at_limit(&mut self, id: events::SessionId, at_ms: u64) -> Option<HotkeyStep> {
        // A cancelled deadline can already be waiting for the runtime lock.
        // The ULID, not a rounded time or shortcut, identifies its owner.
        if self.recorder.active_session_id() != Some(id)
            || !matches!(
                self.coordinator.state(),
                hotkeys::CaptureState::Capturing { .. }
            )
        {
            return None;
        }
        // Chord is the coordinator's unconditional stop in both modes. It
        // preserves the tail even if a toggle bounce occurred just before us.
        let role = self.active_shortcut_role?;
        Some(self.apply_hotkey_signal(role, hotkeys::Signal::Chord { at_ms }))
    }

    fn should_accept_shortcut_signal(
        &self,
        role: HotkeyShortcutRole,
        signal: hotkeys::Signal,
    ) -> bool {
        if matches!(signal, hotkeys::Signal::Tick { .. }) {
            return true;
        }
        if matches!(self.coordinator.state(), hotkeys::CaptureState::Idle)
            && matches!(signal, hotkeys::Signal::Press { .. })
        {
            return true;
        }
        self.active_shortcut_role == Some(role)
    }
}

#[cfg(desktop)]
fn apply_selected_asr_to_runtime(
    snapshot: &settings::AppSnapshot,
    app_data_dir: &Path,
    runtime: &HotkeyRuntimeHandle,
) -> Result<Option<engine::EngineLane>, AsrRuntimeUpdateError> {
    runtime.apply_asr_adapter_state(selected_asr_runtime_state(
        &snapshot.settings.first_run,
        &models::source_tree_registry_path(),
        &app_data_dir.join("models"),
    ))
}

#[cfg(desktop)]
fn complete_asr_runtime_update(
    state: &RuntimeSnapshot,
    result: Result<Option<engine::EngineLane>, AsrRuntimeUpdateError>,
) -> Result<settings::AppSnapshot, String> {
    match result {
        Ok(Some(lane)) => state.mark_asr_adapter_ready(lane),
        Ok(None) => {}
        Err(err @ AsrRuntimeUpdateError::Warmup(_)) => {
            let detail = err.to_string();
            state.mark_asr_adapter_warmup_failed(&detail);
        }
        Err(err) => return Err(err.to_string()),
    }
    Ok(state.snapshot())
}

#[cfg(desktop)]
fn first_run_pending_asr_runtime_status(
    selected_model_id: Option<String>,
    lane: Option<String>,
) -> settings::FirstRunAsrRuntimeStatus {
    settings::FirstRunAsrRuntimeStatus {
        state: settings::FirstRunAsrRuntimeState::Pending,
        selected_model_id,
        lane,
        runtime: None,
        artifact_path: None,
        artifact_size_bytes: None,
        adapter_ready: false,
        detail: "Local ASR runtime is waiting for model artifact verification.".to_string(),
        proof_requirement:
            "Refresh model readiness and load a real ASR adapter before claiming transcript output."
                .to_string(),
    }
}

#[cfg(desktop)]
fn first_run_asr_runtime_status(
    state: &engine::LocalAsrAdapterState,
) -> settings::FirstRunAsrRuntimeStatus {
    match state {
        engine::LocalAsrAdapterState::Pending {
            selected_model_id,
            lane,
        } => settings::FirstRunAsrRuntimeStatus {
            state: settings::FirstRunAsrRuntimeState::Pending,
            selected_model_id: selected_model_id.clone(),
            lane: Some(engine_lane_snapshot_label(*lane).to_string()),
            runtime: None,
            artifact_path: None,
            artifact_size_bytes: None,
            adapter_ready: false,
            detail: selected_model_id
                .as_ref()
                .map(|model_id| {
                    format!(
                        "Local ASR runtime is waiting for a verified artifact for {model_id}."
                    )
                })
                .unwrap_or_else(|| {
                    "Local ASR runtime is waiting for a selected model.".to_string()
                }),
            proof_requirement:
                "A selected ASR model must verify under app-data models/ before inference can load."
                    .to_string(),
        },
        engine::LocalAsrAdapterState::Blocked {
            selected_model_id,
            lane,
            reason,
        } => settings::FirstRunAsrRuntimeStatus {
            state: settings::FirstRunAsrRuntimeState::Blocked,
            selected_model_id: selected_model_id.clone(),
            lane: Some(engine_lane_snapshot_label(*lane).to_string()),
            runtime: None,
            artifact_path: None,
            artifact_size_bytes: None,
            adapter_ready: false,
            detail: format!("Selected ASR runtime is blocked: {reason}"),
            proof_requirement:
                "Resolve the selected model artifact or registry error before claiming local ASR readiness."
                    .to_string(),
        },
        engine::LocalAsrAdapterState::VerifiedArtifact { spec } => {
            settings::FirstRunAsrRuntimeStatus {
                state: settings::FirstRunAsrRuntimeState::VerifiedArtifact,
                selected_model_id: Some(spec.model_id.clone()),
                lane: Some(engine_lane_snapshot_label(spec.lane).to_string()),
                runtime: Some(spec.runtime.clone()),
                artifact_path: Some(spec.artifact_path.display().to_string()),
                artifact_size_bytes: Some(spec.artifact_size_bytes),
                adapter_ready: false,
                detail: format!(
                    "Verified {} artifact is ready; adapter warmup has not completed in the active build.",
                    spec.runtime
                ),
                proof_requirement:
                    "Do not claim first-dictation readiness until a real adapter warms this artifact and passes the golden-clip latency gate."
                        .to_string(),
            }
        }
    }
}

#[cfg(desktop)]
fn engine_lane_snapshot_label(lane: engine::EngineLane) -> &'static str {
    match lane {
        engine::EngineLane::LocalCpu => "cpu",
        engine::EngineLane::LocalGpu => "gpu",
        engine::EngineLane::ByokCloud => "byok_cloud",
    }
}

#[cfg(desktop)]
fn selected_asr_runtime_state(
    first_run: &settings::FirstRunStatus,
    registry_path: &Path,
    models_dir: &Path,
) -> engine::LocalAsrAdapterState {
    let selected_model_id = first_run.selected_asr_model_id.clone();
    let fallback_lane = selected_model_id
        .as_deref()
        .and_then(|model_id| {
            first_run
                .asr_candidates
                .iter()
                .find(|candidate| candidate.id == model_id)
        })
        .and_then(|candidate| candidate.lane.as_deref())
        .map(|lane| local_engine_lane(Some(lane)))
        .unwrap_or(engine::EngineLane::LocalCpu);

    let Some(model_id) = selected_model_id.clone() else {
        return engine::LocalAsrAdapterState::Pending {
            selected_model_id: None,
            lane: fallback_lane,
        };
    };

    let registry = match models::ModelRegistry::load(registry_path) {
        Ok(registry) => registry,
        Err(err) => {
            return engine::LocalAsrAdapterState::Blocked {
                selected_model_id,
                lane: fallback_lane,
                reason: format!("model registry unavailable: {err}"),
            };
        }
    };
    let model = match registry.require(&model_id) {
        Ok(model) => model,
        Err(err) => {
            return engine::LocalAsrAdapterState::Blocked {
                selected_model_id,
                lane: fallback_lane,
                reason: err.to_string(),
            };
        }
    };
    let lane = effective_model_engine_lane(model);
    if model.task != models::ModelTask::Asr {
        return engine::LocalAsrAdapterState::Blocked {
            selected_model_id,
            lane,
            reason: format!("selected model task is {:?}", model.task),
        };
    }

    match model.verify_artifact(models_dir) {
        Ok(models::ModelArtifactStatus::Ready { path, size_bytes }) => {
            engine::LocalAsrAdapterState::VerifiedArtifact {
                spec: engine::LocalAsrAdapterSpec {
                    model_id,
                    lane,
                    runtime: model.runtime.clone(),
                    artifact_path: path,
                    artifact_size_bytes: size_bytes,
                },
            }
        }
        Ok(models::ModelArtifactStatus::Missing { path }) => {
            engine::LocalAsrAdapterState::Blocked {
                selected_model_id,
                lane,
                reason: format!("selected artifact is missing at {}", path.display()),
            }
        }
        Err(err) => engine::LocalAsrAdapterState::Blocked {
            selected_model_id,
            lane,
            reason: err.to_string(),
        },
    }
}

#[cfg(desktop)]
fn local_engine_lane(lane: Option<&str>) -> engine::EngineLane {
    match lane {
        Some("gpu") => engine::EngineLane::LocalGpu,
        Some("byok") | Some("cloud") => engine::EngineLane::ByokCloud,
        _ => engine::EngineLane::LocalCpu,
    }
}

#[cfg(desktop)]
fn effective_model_engine_lane(model: &models::ModelEntry) -> engine::EngineLane {
    let requested = local_engine_lane(model.lane.as_deref());
    if requested == engine::EngineLane::LocalGpu
        && model.runtime == "whisper.cpp"
        && !cfg!(all(target_os = "macos", feature = "asr-whisper-metal"))
    {
        engine::EngineLane::LocalCpu
    } else {
        requested
    }
}

#[cfg(desktop)]
fn effective_model_lane_label(model: &models::ModelEntry) -> Option<String> {
    model
        .lane
        .as_ref()
        .map(|_| engine_lane_snapshot_label(effective_model_engine_lane(model)).to_string())
}

#[cfg(desktop)]
fn focus_target(target: &profiles::SessionTarget) -> inject::FocusTarget {
    match target.source {
        profiles::TargetSource::Detected => inject::FocusTarget::detected(target.app.clone()),
        profiles::TargetSource::Unknown => inject::FocusTarget::unknown(target.app.clone()),
    }
}

#[cfg(desktop)]
fn signal_at_ms(signal: hotkeys::Signal) -> u64 {
    match signal {
        hotkeys::Signal::Press { at_ms }
        | hotkeys::Signal::Release { at_ms }
        | hotkeys::Signal::Tick { at_ms }
        | hotkeys::Signal::Chord { at_ms } => at_ms,
    }
}

/// Bindings the global-shortcut plugin cannot serve on this platform, owned by
/// a native listener instead: bare and Shift+Right-Alt on Windows (`WM_INPUT`,
/// ADR-0022) and macOS (`CGEventTap`, ADR-0025).
#[cfg(desktop)]
fn served_by_native_listener(shortcut: &tauri_plugin_global_shortcut::Shortcut) -> bool {
    cfg!(any(target_os = "windows", target_os = "macos"))
        && shortcut.key == tauri_plugin_global_shortcut::Code::AltRight
}

#[cfg(desktop)]
fn hotkey_coordinator_from_settings(
    mode: settings::HotkeyModeSetting,
    capture: settings::CaptureSettings,
) -> hotkeys::CaptureCoordinator {
    hotkeys::CaptureCoordinator::new(
        hotkey_mode_from_setting(mode),
        hotkeys::CaptureConfig {
            min_capture_ms: capture.min_capture_ms,
            tail_buffer_ms: capture.tail_buffer_ms,
            debounce_ms: capture.debounce_ms,
        },
    )
}

#[cfg(desktop)]
fn hotkey_mode_from_setting(mode: settings::HotkeyModeSetting) -> hotkeys::HotkeyMode {
    match mode {
        settings::HotkeyModeSetting::PushToTalk => hotkeys::HotkeyMode::PushToTalk,
        settings::HotkeyModeSetting::Toggle => hotkeys::HotkeyMode::Toggle,
    }
}

#[cfg(desktop)]
fn shortcut_from_binding(
    binding: &str,
) -> Result<tauri_plugin_global_shortcut::Shortcut, settings::SettingsError> {
    use tauri_plugin_global_shortcut::{Code, Modifiers, Shortcut};

    match settings::normalize_hotkey_binding(binding)?.as_str() {
        settings::DEFAULT_HOTKEY_BINDING => Ok(Shortcut::new(None, Code::AltRight)),
        "F13" => Ok(Shortcut::new(None, Code::F13)),
        "F14" => Ok(Shortcut::new(None, Code::F14)),
        "Control+Space" => Ok(Shortcut::new(Some(Modifiers::CONTROL), Code::Space)),
        "Shift+F13" => Ok(Shortcut::new(Some(Modifiers::SHIFT), Code::F13)),
        other => Err(settings::SettingsError::InvalidHotkeyBinding(
            other.to_string(),
        )),
    }
}

#[cfg(desktop)]
fn cleanup_override_shortcut_from_binding(
    binding: &str,
) -> Result<tauri_plugin_global_shortcut::Shortcut, settings::SettingsError> {
    use tauri_plugin_global_shortcut::{Code, Modifiers, Shortcut};

    let compact = binding
        .trim()
        .chars()
        .filter(|ch| !ch.is_whitespace() && *ch != '-' && *ch != '_')
        .flat_map(char::to_lowercase)
        .collect::<String>();

    match compact.as_str() {
        "shift+rightalt" | "shiftrightalt" | "shift+rightoption" | "shiftrightoption" => {
            Ok(Shortcut::new(Some(Modifiers::SHIFT), Code::AltRight))
        }
        _ => Err(settings::SettingsError::InvalidHotkeyBinding(
            binding.trim().to_string(),
        )),
    }
}

#[cfg(desktop)]
fn elapsed_ms(started: Instant) -> u64 {
    started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64
}

#[cfg(desktop)]
fn apply_hotkey_first_run_proof_to_snapshot(
    state: &RuntimeSnapshot,
    proof: HotkeyRuntimeFirstRunProof,
) {
    if proof.microphone_permission_ready {
        state.mark_microphone_permission_ready();
    }

    if proof.first_dictation_completed {
        if let Err(err) = state.mark_first_dictation_completed() {
            eprintln!("Kaydence first dictation completion save failed: {err}");
        }
    }
}

#[cfg(desktop)]
fn apply_platform_permission_proofs_to_snapshot(
    state: &RuntimeSnapshot,
    proofs: &[inject::PlatformPermissionProof],
) {
    for proof in proofs {
        state.mark_permission_requirement_ready(proof.requirement_id, proof.detail, proof.action);
    }
}

#[cfg(desktop)]
fn apply_hotkey_first_run_proof<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    proof: HotkeyRuntimeFirstRunProof,
) {
    apply_hotkey_first_run_proof_to_snapshot(&app.state::<RuntimeSnapshot>(), proof);
}

#[cfg(desktop)]
fn raw_text_from_events(events: &[events::SessionEvent]) -> String {
    events
        .iter()
        .filter_map(|event| match event {
            events::SessionEvent::RawFinal { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join(" ")
        .trim()
        .to_string()
}

#[cfg(desktop)]
fn launch_tail<T>(task: T, spawn: impl FnOnce(T) -> std::io::Result<()>)
where
    T: FnOnce() + Clone,
{
    // The input cutoff runs independently. If the OS cannot start a tail
    // worker, finish here so the stream and writer are reclaimed as well.
    if spawn(task.clone()).is_err() {
        task();
    }
}

#[cfg(desktop)]
fn schedule_tail_tick<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    runtime: &Arc<Mutex<HotkeyRuntime>>,
    started: Instant,
    ends_ms: u64,
) {
    let runtime = Arc::clone(runtime);
    launch_tail(
        move || {
            use tauri::Manager;

            let sleep_ms = ends_ms.saturating_sub(elapsed_ms(started));
            if sleep_ms > 0 {
                std::thread::sleep(Duration::from_millis(sleep_ms));
            }
            // The last accepted packet must precede Processing, even if
            // the watchdog worker or a native field probe ran late.
            {
                let Ok(rt) = runtime.lock() else {
                    return;
                };
                if !matches!(rt.coordinator.state(), hotkeys::CaptureState::Finalizing { ends_ms: deadline, .. } if deadline == ends_ms)
                {
                    return;
                }
                rt.recorder.close_input();
            }
            {
                let capsule = app.state::<Arc<CapsuleStateStore>>();
                let processing = capsule.set_snapshot(CapsuleStateSnapshot {
                    state: "processing".to_string(),
                    ..capsule.snapshot(current_unix_ms())
                });
                emit_capsule_state(&app, &processing);
            }
            let at_ms = elapsed_ms(started);
            let proof = match runtime.lock() {
                Ok(mut runtime) => {
                    // The runtime publishes a sanitized terminal state on failure.
                    let _ = runtime.handle_signal(hotkeys::Signal::Tick { at_ms });
                    runtime.take_first_run_proof()
                }
                Err(_) => {
                    eprintln!("Kaydence hotkey runtime lock poisoned during tail tick");
                    HotkeyRuntimeFirstRunProof::default()
                }
            };
            apply_hotkey_first_run_proof(&app, proof);
            let snap = app
                .state::<Arc<CapsuleStateStore>>()
                .snapshot(current_unix_ms());
            emit_capsule_state(&app, &snap);
        },
        |job| {
            std::thread::Builder::new()
                .name("dictation-tail".into())
                .spawn(job)
                .map(drop)
        },
    );
}

/// The one hotkey dispatch path (ADR-0022 + ADR-0023). Every edge source runs
/// the same four steps in order:
///
/// 1. `mark_input_permission_ready`;
/// 2. runtime lock, then [`HotkeyRuntime::apply_hotkey_signal`] (under the lock);
/// 3. first-run proof;
/// 4. tail tick, whenever one is returned.
///
/// The global-shortcut plugin and the Windows Right-Alt listener call this
/// directly. The compositor control socket and the shared capture timer keep
/// their own lock scope (they need the capture state before and after), and run
/// steps 1 and 3–4 through [`finish_hotkey_signal`]. A poisoned lock is logged,
/// never a panic.
#[cfg(desktop)]
fn dispatch_hotkey_signal<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    runtime: &Arc<Mutex<HotkeyRuntime>>,
    started: Instant,
    role: HotkeyShortcutRole,
    signal: hotkeys::Signal,
) {
    use tauri::Manager;

    app.state::<RuntimeSnapshot>().mark_input_permission_ready();
    let outcome = match runtime.lock() {
        Ok(mut runtime) => runtime.apply_hotkey_signal(role, signal),
        Err(_) => {
            eprintln!("Kaydence hotkey runtime lock poisoned");
            (None, HotkeyRuntimeFirstRunProof::default())
        }
    };
    finish_hotkey_signal(app, runtime, started, outcome);
}

/// Steps 3–4 of [`dispatch_hotkey_signal`], shared by every hotkey source.
#[cfg(desktop)]
fn finish_hotkey_signal<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    runtime: &Arc<Mutex<HotkeyRuntime>>,
    started: Instant,
    (tail_wake_ms, proof): (Option<u64>, HotkeyRuntimeFirstRunProof),
) {
    use tauri::Manager;

    apply_hotkey_first_run_proof(app, proof);
    let snap = app
        .state::<Arc<CapsuleStateStore>>()
        .snapshot(current_unix_ms());
    emit_capsule_state(app, &snap);
    if snap.state == "listening" {
        live_preview::launch(app, &snap);
    }
    if let Some(ends_ms) = tail_wake_ms {
        schedule_tail_tick(app.clone(), runtime, started, ends_ms);
    }
}

/// Feeds native Right-Alt / Right-Option edges (Windows Raw Input ADR-0022;
/// macOS CGEventTap ADR-0025) into the same runtime path as the plugin.
/// The role is fixed at press time for the whole hold.
#[cfg(any(target_os = "windows", target_os = "macos"))]
struct RightAltRuntimeSink {
    app: tauri::AppHandle,
    runtime: Arc<Mutex<HotkeyRuntime>>,
    started: Instant,
    hold_role: Mutex<Option<HotkeyShortcutRole>>,
}

#[cfg(any(target_os = "windows", target_os = "macos"))]
impl RightAltRuntimeSink {
    fn owns_hold(&self, shift: bool) -> bool {
        use tauri::Manager;

        self.app
            .state::<HotkeyRuntimeHandle>()
            .right_alt_role(shift)
            .is_some()
    }

    fn deliver_edge(&self, edge: hotkeys::raw_key::RightAltEdge, at: Instant) {
        use hotkeys::raw_key::RightAltEdge;
        use tauri::Manager;

        let at_ms = at
            .saturating_duration_since(self.started)
            .as_millis()
            .min(u128::from(u64::MAX)) as u64;
        let mut hold_role = self
            .hold_role
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let (role, signal) = match edge {
            RightAltEdge::Down { shift } => {
                *hold_role = self
                    .app
                    .state::<HotkeyRuntimeHandle>()
                    .right_alt_role(shift);
                (*hold_role, hotkeys::Signal::Press { at_ms })
            }
            RightAltEdge::Chord => (*hold_role, hotkeys::Signal::Chord { at_ms }),
            RightAltEdge::Up => (hold_role.take(), hotkeys::Signal::Release { at_ms }),
        };
        drop(hold_role);
        if let Some(role) = role {
            dispatch_hotkey_signal(&self.app, &self.runtime, self.started, role, signal);
        }
    }
}

#[cfg(target_os = "windows")]
impl hotkeys::windows::RightAltSink for RightAltRuntimeSink {
    fn owns(&self, shift: bool) -> bool {
        self.owns_hold(shift)
    }

    fn deliver(&self, edge: hotkeys::raw_key::RightAltEdge, at: Instant) {
        self.deliver_edge(edge, at);
    }
}

#[cfg(target_os = "macos")]
impl hotkeys::macos::RightOptionSink for RightAltRuntimeSink {
    fn owns(&self, shift: bool) -> bool {
        self.owns_hold(shift)
    }

    fn deliver(&self, edge: hotkeys::raw_key::RightAltEdge, at: Instant) {
        self.deliver_edge(edge, at);
    }
}

#[cfg(desktop)]
fn install_global_hotkey(app: &tauri::App) -> Result<(), Box<dyn std::error::Error>> {
    use hotkeys::Signal;
    use tauri::Manager;
    use tauri_plugin_global_shortcut::ShortcutState;

    let app_data_dir = app.path().app_data_dir()?;
    let settings = app.state::<RuntimeSnapshot>().snapshot().settings;
    let shortcut = shortcut_from_binding(&settings.hotkey.primary_binding)?;
    let cleanup_override_shortcut = match cleanup_override_shortcut_from_binding(
        &settings.hotkey.secondary_dial_override_binding,
    ) {
        Ok(override_shortcut) if override_shortcut != shortcut => Some(override_shortcut),
        Ok(_) => {
            eprintln!(
                "Kaydence cleanup override hotkey disabled: override chord matches primary hotkey"
            );
            None
        }
        Err(err) => {
            eprintln!("Kaydence cleanup override hotkey disabled: {err}");
            None
        }
    };
    let capsule = Arc::clone(&*app.state::<Arc<CapsuleStateStore>>());
    let mut runtime = HotkeyRuntime::new(app_data_dir, &settings, capsule)?;
    let warmup_started = Instant::now();
    match runtime.warm_up_asr() {
        Ok(Some(lane)) => {
            app.state::<RuntimeSnapshot>().mark_asr_adapter_ready(lane);
            println!(
                "Kaydence ASR startup warmup complete: lane={} elapsed_ms={}",
                engine_lane_snapshot_label(lane),
                elapsed_ms(warmup_started)
            );
        }
        Ok(None) => {}
        Err(err) => {
            app.state::<RuntimeSnapshot>()
                .mark_asr_adapter_warmup_failed(&err.to_string());
            eprintln!("Kaydence ASR startup warmup failed: {err}");
        }
    }
    let runtime = Arc::new(Mutex::new(runtime));
    let started = Instant::now();
    // Install the safety worker before making any recording shortcut available.
    // The same limit covers native, plugin and compositor starts.
    let timer_runtime = Arc::downgrade(&runtime);
    let timer_app = app.handle().clone();
    let timer = capture_timer::CaptureTimer::start(started, move |id| {
        let Some(runtime) = timer_runtime.upgrade() else {
            return;
        };
        let outcome = runtime
            .lock()
            .ok()
            .and_then(|mut rt| rt.stop_at_limit(id, elapsed_ms(started)));
        if let Some(outcome) = outcome {
            finish_hotkey_signal(&timer_app, &runtime, started, outcome);
        }
    })?;
    runtime
        .lock()
        .map_err(|_| "Recorder unavailable")?
        .capture_timer = Some(timer);
    let handler_runtime = Arc::clone(&runtime);

    app.handle().plugin(
        tauri_plugin_global_shortcut::Builder::new()
            .with_handler(move |app, observed, event| {
                let shortcut_role = app.state::<HotkeyRuntimeHandle>().shortcut_role(observed);
                let Some(shortcut_role) = shortcut_role else {
                    return;
                };
                let at_ms = started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
                let signal = match event.state() {
                    ShortcutState::Pressed => Signal::Press { at_ms },
                    ShortcutState::Released => Signal::Release { at_ms },
                };
                dispatch_hotkey_signal(app, &handler_runtime, started, shortcut_role, signal);
            })
            .build(),
    )?;

    let handle = app.state::<HotkeyRuntimeHandle>();
    handle.set_runtime(Arc::clone(&runtime));
    // Windows Right-Alt (ADR-0022) & macOS Right-Option (ADR-0025): start the
    // native modifier listener before registering, so `register_shortcut`
    // reports its outcome and an ungranted/failed listener either degrades to
    // the TCC-free Carbon fallback on macOS or surfaces honestly (invariant 3).
    #[cfg(target_os = "windows")]
    handle.start_right_alt_listener(app.handle().clone(), Arc::clone(&runtime), started);
    #[cfg(target_os = "macos")]
    handle.start_right_option_listener(app.handle().clone(), Arc::clone(&runtime), started);
    // Wayland hotkey (ADR-0023): the compositor runs `<app> record …`, which
    // reaches this runtime over the local control socket (a no-op off Linux).
    // Started before the native grab so a Wayland session keeps a working path
    // even when the X11 grab is refused.
    handle.control_ready.store(
        install_control_socket(app.handle(), &runtime, started),
        std::sync::atomic::Ordering::Release,
    );
    let compositor = hotkeys::control::compositor_hotkey_status();
    match handle.register_shortcut(app.handle(), shortcut) {
        Ok(()) => {
            handle.set_primary_shortcut(shortcut);
        }
        #[cfg(target_os = "macos")]
        Err(err) if shortcut.key == tauri_plugin_global_shortcut::Code::AltRight => {
            // ADR-0025: gracefully fall back to TCC-free Carbon bindings
            // (`Control+Space`, then `F13`) so dictation works immediately even
            // before Accessibility TCC is granted for bare Right Option.
            let mut registered_fallback = None;
            for candidate in [
                hotkeys::macos::MACOS_TCC_FALLBACK_PRIMARY,
                hotkeys::macos::MACOS_TCC_FALLBACK_SECONDARY,
            ] {
                if let Ok(fb_shortcut) = shortcut_from_binding(candidate) {
                    if handle.register_shortcut(app.handle(), fb_shortcut).is_ok() {
                        handle.set_primary_shortcut(fb_shortcut);
                        registered_fallback = Some(candidate);
                        break;
                    }
                }
            }
            if let Some(fb) = registered_fallback {
                let msg = format!("{err} (active TCC-free fallback: {fb})");
                eprintln!("{} {msg}", settings::APP_NAME);
            } else {
                return Err(err.into());
            }
        }
        // On Wayland a compositor binding replaces the grab entirely.
        Err(err) if compositor == hotkeys::control::CompositorHotkey::Bound => {
            eprintln!("Kaydence native hotkey grab unavailable ({err}); compositor binding active");
        }
        Err(err) => {
            return Err(
                match hotkeys::control::wayland_hotkey_guidance(compositor) {
                    Some(guidance) => format!("{err}. {guidance}").into(),
                    None => err.into(),
                },
            );
        }
    };
    if let Some(override_shortcut) = cleanup_override_shortcut {
        match handle.register_shortcut(app.handle(), override_shortcut) {
            Ok(()) => handle.set_cleanup_override_shortcut(Some(override_shortcut)),
            Err(err) => {
                eprintln!("Kaydence cleanup override hotkey registration failed: {err}");
                handle.set_cleanup_override_shortcut(None);
            }
        }
    } else {
        handle.set_cleanup_override_shortcut(None);
    }
    handle.report_registration(&app.state::<RuntimeSnapshot>(), compositor);
    Ok(())
}

/// Serve the compositor control socket (Linux; a no-op elsewhere).
#[cfg(desktop)]
fn install_control_socket<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    runtime: &Arc<Mutex<HotkeyRuntime>>,
    started: Instant,
) -> bool {
    let app = app.clone();
    let runtime = Arc::clone(runtime);
    match hotkeys::control::serve(move |cmd| control_command(&app, &runtime, started, cmd)) {
        Ok(Some(_)) => true,
        Ok(None) => false,
        Err(err) => {
            eprintln!("{} control socket unavailable: {err}", settings::APP_NAME);
            false
        }
    }
}

/// One `record <verb>` from a compositor binding → the same hotkey edge the
/// native grab would produce, decided and applied under one runtime lock.
#[cfg(desktop)]
fn control_command<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    runtime: &Arc<Mutex<HotkeyRuntime>>,
    started: Instant,
    cmd: hotkeys::ControlCommand,
) -> Result<&'static str, &'static str> {
    use tauri::Manager;

    // Non-blocking Status fast-path (D9): `kaydence-ctl record status` reads the
    // atomic status mirror whenever ASR inference holds `runtime.lock()`, so
    // status-bar polling never stalls behind multi-hundred-ms ASR passes.
    if cmd == hotkeys::ControlCommand::Status {
        return match runtime.try_lock() {
            Ok(rt) => Ok(hotkeys::status_label(rt.coordinator.state())),
            Err(_) => Ok(app.state::<Arc<CapsuleStateStore>>().control_status_label()),
        };
    }

    let at_ms = elapsed_ms(started);
    if matches!(
        cmd,
        hotkeys::ControlCommand::Start | hotkeys::ControlCommand::Toggle
    ) {
        // Only the start side demonstrates a recording command. Polling
        // and stray releases cannot prove a usable compositor shortcut.
        let snapshot = app.state::<RuntimeSnapshot>();
        let first_run = snapshot.snapshot().settings.first_run;
        if !first_run.hotkey_registered {
            snapshot.mark_hotkey_registered();
        }
        if !first_run.input_permission_ready {
            snapshot.mark_input_permission_ready();
        }
    }
    let capsule = app.state::<Arc<CapsuleStateStore>>();
    let (outcome, label) = control_step(runtime, &capsule, cmd, at_ms)?;
    if let Some(step) = outcome {
        finish_hotkey_signal(app, runtime, started, step);
    }
    Ok(label)
}

#[cfg(desktop)]
fn control_step(
    runtime: &Mutex<HotkeyRuntime>,
    capsule: &CapsuleStateStore,
    cmd: hotkeys::ControlCommand,
    at_ms: u64,
) -> Result<(Option<HotkeyStep>, &'static str), &'static str> {
    control_step_on_wait(runtime, capsule, cmd, at_ms, || {})
}

#[cfg(desktop)]
fn control_step_on_wait(
    runtime: &Mutex<HotkeyRuntime>,
    capsule: &CapsuleStateStore,
    cmd: hotkeys::ControlCommand,
    at_ms: u64,
    on_wait: impl FnOnce(),
) -> Result<(Option<HotkeyStep>, &'static str), &'static str> {
    use hotkeys::{CaptureState, ControlCommand};
    let mut queued_stop = false;
    let mut rt = match runtime.try_lock() {
        Ok(rt) => rt,
        Err(std::sync::TryLockError::Poisoned(_)) => return Err("recorder-unavailable"),
        Err(std::sync::TryLockError::WouldBlock) => {
            let status = capsule.control_status_label();
            // A mic-status read or pause also holds this lock. Losing key-up
            // there would leave the mic running. Keep ASR and status fast paths.
            if status == "finalizing"
                || !(cmd == ControlCommand::Stop
                    || (cmd == ControlCommand::Toggle && status == "recording"))
            {
                return Ok((None, status));
            }
            queued_stop = true;
            on_wait();
            runtime.lock().map_err(|_| "recorder-unavailable")?
        }
    };
    let before = rt.coordinator.state();
    if (queued_stop && before == CaptureState::Idle)
        || matches!(before, CaptureState::Capturing { started_ms, .. } if started_ms > at_ms)
    {
        return Ok((None, hotkeys::status_label(before)));
    }
    let role = rt
        .active_shortcut_role
        .unwrap_or(HotkeyShortcutRole::Primary);
    let outcome =
        hotkeys::control_signal(rt.coordinator.mode(), before, cmd, at_ms).map(|signal| {
            // An explicit Stop must also end a toggle inside the 30 ms
            // press-debounce window. Preserve short-tap discard semantics.
            let stop = if cmd == ControlCommand::Stop
                && rt.coordinator.mode() == hotkeys::HotkeyMode::Toggle
            {
                hotkeys::Signal::Chord { at_ms }
            } else {
                signal
            };
            rt.apply_hotkey_signal(role, stop)
        });
    let label = hotkeys::status_label(rt.coordinator.state());
    capsule.set_control_status_label(label);
    Ok((outcome, label))
}

#[cfg(desktop)]
const MAIN_WINDOW_LABEL: &str = "main";
#[cfg(desktop)]
const TRAY_OPEN_ID: &str = "tray-open";
#[cfg(desktop)]
const TRAY_QUIT_ID: &str = "tray-quit";

#[cfg(desktop)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MainWindowOpenAction {
    FocusExisting,
    CreateFromConfig,
}

#[cfg(desktop)]
#[derive(Debug, Default)]
struct DesktopLifecycle {
    window_close_pending: AtomicBool,
}

#[cfg(desktop)]
impl DesktopLifecycle {
    fn mark_window_close(&self) {
        self.window_close_pending.store(true, Ordering::SeqCst);
    }

    fn cancel_window_close(&self) {
        self.window_close_pending.store(false, Ordering::SeqCst);
    }

    fn should_keep_running_after_exit_request(&self, code: Option<i32>) -> bool {
        self.window_close_pending.swap(false, Ordering::SeqCst) && code.is_none()
    }
}

#[cfg(desktop)]
fn main_window_open_action(window_exists: bool) -> MainWindowOpenAction {
    if window_exists {
        MainWindowOpenAction::FocusExisting
    } else {
        MainWindowOpenAction::CreateFromConfig
    }
}

/// Carry out a user close of the cockpit: destroy the WebView, keep the
/// tray-owned runtime (AGENTS.md invariant 7). Called from the app-level
/// `RunEvent` callback, never a `Builder::on_window_event` listener: Tauri
/// attaches those asynchronously (a posted `AddEventListener` message), so a
/// close in the first few hundred ms after the window appears bypassed them
/// and the whole process exited (ADR-0021). The app callback is live from the
/// first event and runs before Tauri checks for `prevent_close`.
#[cfg(desktop)]
fn intercept_main_window_close(
    app: &tauri::AppHandle,
    lifecycle: &DesktopLifecycle,
    api: &tauri::CloseRequestApi,
) {
    app.state::<Arc<CapsuleStateStore>>()
        .preview
        .set_enabled(false);
    lifecycle.mark_window_close();
    // Not yet registered with the manager: Tauri's default close destroys the
    // window, and the pending flag still keeps the tray runtime alive.
    let Some(window) = app.get_webview_window(MAIN_WINDOW_LABEL) else {
        return;
    };
    api.prevent_close();
    if let Err(err) = window.destroy() {
        lifecycle.cancel_window_close();
        eprintln!("{} window close failed: {err}", settings::APP_NAME);
    }
}

#[cfg(desktop)]
fn open_main_window(app: &tauri::AppHandle) -> Result<(), String> {
    match main_window_open_action(app.get_webview_window(MAIN_WINDOW_LABEL).is_some()) {
        MainWindowOpenAction::FocusExisting => {
            let window = app
                .get_webview_window(MAIN_WINDOW_LABEL)
                .ok_or_else(|| "Main window disappeared before it could be focused".to_string())?;
            window.unminimize().map_err(|err| err.to_string())?;
            window.show().map_err(|err| err.to_string())?;
            window.set_focus().map_err(|err| err.to_string())
        }
        MainWindowOpenAction::CreateFromConfig => {
            let config = app
                .config()
                .app
                .windows
                .iter()
                .find(|window| window.label == MAIN_WINDOW_LABEL)
                .ok_or_else(|| "Main window configuration is missing".to_string())?;
            tauri::WebviewWindowBuilder::from_config(app, config)
                .map_err(|err| err.to_string())?
                .build()
                .map(|_| ())
                .map_err(|err| err.to_string())
        }
    }
}

#[cfg(desktop)]
fn install_tray(app: &mut tauri::App) -> tauri::Result<()> {
    use tauri::menu::{Menu, MenuItem};
    use tauri::tray::TrayIconBuilder;

    let open = MenuItem::with_id(
        app,
        TRAY_OPEN_ID,
        format!("Open {}", settings::APP_NAME),
        true,
        None::<&str>,
    )?;
    let quit = MenuItem::with_id(
        app,
        TRAY_QUIT_ID,
        format!("Quit {}", settings::APP_NAME),
        true,
        None::<&str>,
    )?;
    let menu = Menu::with_items(app, &[&open, &quit])?;
    let mut tray = TrayIconBuilder::with_id("main")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .tooltip(settings::APP_NAME);
    if let Some(icon) = app.default_window_icon().cloned() {
        tray = tray.icon(icon);
    }
    tray.build(app)?;
    Ok(())
}

#[cfg(desktop)]
fn spawn_background_retention_sweeper(app: tauri::AppHandle, app_data_dir: PathBuf) {
    let run_once = |app_handle: &tauri::AppHandle, dir: &Path| {
        use tauri::Manager;
        let retention_days = app_handle
            .state::<RuntimeSnapshot>()
            .snapshot()
            .settings
            .privacy
            .history_retention_days;
        if let Ok(mut store) = history::HistoryStore::open(dir) {
            let _ = app_handle
                .state::<HotkeyRuntimeHandle>()
                .while_capture_idle(|| {
                    if let Err(err) = store.sweep_retention(retention_days, dir) {
                        eprintln!("{} retention sweep failed: {err}", settings::APP_NAME);
                    }
                    Ok(())
                });
        }
    };

    // Immediate startup sweep so expired rows/WALs are cleaned even if the user
    // never opens the History view (D9).
    run_once(&app, &app_data_dir);

    let _ = std::thread::Builder::new()
        .name("kaydence-retention".into())
        .spawn(move || loop {
            std::thread::sleep(Duration::from_secs(RETENTION_SWEEP_INTERVAL_SECS));
            run_once(&app, &app_data_dir);
        });
}

/// Periodic non-blocking sweep evicting resident ASR scratch buffers (`WhisperState`,
/// and `WhisperContext` for oversized `> 180 MiB` models such as `large-v3-turbo`)
/// after their configured `IdleResidencyPolicy` TTL expires (ADR-0026).
#[cfg(desktop)]
fn spawn_background_asr_idle_sweeper(app: tauri::AppHandle) {
    let _ = std::thread::Builder::new()
        .name("kaydence-asr-idle-ttl".into())
        .spawn(move || loop {
            std::thread::sleep(Duration::from_secs(15));
            use tauri::Manager;
            let _ = app
                .state::<HotkeyRuntimeHandle>()
                .evict_idle_asr_if_idle(Instant::now());
        });
}

/// Run the Kaydence desktop app. Called by the thin `main.rs` binary.
///
/// Run the Tauri shell plus the current hotkey/audio/pipeline runtime.
pub fn run() {
    // WHISPER_DEBUG logs token contents even with print_realtime off.
    // Neither logging backend is enabled. Install before any native inference,
    // leaving the separate developer bench binaries their backend diagnostics.
    #[cfg(feature = "asr-whisper")]
    whisper_rs::install_logging_hooks();
    if let Some(warning) = privacy_fs::sanitize_ort_dylib_env_for_release() {
        eprintln!("{} security guard: {warning}", settings::APP_NAME);
    }

    let builder = tauri::Builder::default();
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    let builder = builder.plugin(tauri_plugin_dialog::init());

    #[cfg(desktop)]
    let lifecycle = DesktopLifecycle::default();
    #[cfg(desktop)]
    let builder = builder
        .on_menu_event(|app, event| match event.id().as_ref() {
            TRAY_OPEN_ID => {
                if let Err(err) = open_main_window(app) {
                    eprintln!("{} window open failed: {err}", settings::APP_NAME);
                }
            }
            TRAY_QUIT_ID => app.exit(0),
            _ => {}
        })
        .on_tray_icon_event(|app, event| {
            use tauri::tray::{MouseButton, MouseButtonState, TrayIconEvent};

            if matches!(
                event,
                TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                }
            ) {
                if let Err(err) = open_main_window(app) {
                    eprintln!("{} window open failed: {err}", settings::APP_NAME);
                }
            }
        });

    let app = builder
        .manage(RuntimeSnapshot::default())
        .manage(HotkeyRuntimeHandle::default())
        .manage(Arc::new(CapsuleStateStore::default()))
        .invoke_handler(tauri::generate_handler![
            app_snapshot,
            select_asr_model,
            set_hotkey_mode,
            set_hotkey_binding,
            set_cleanup_dial,
            list_app_cleanup_rules,
            set_app_cleanup_rule,
            refresh_model_readiness,
            install_model_artifact,
            first_run_model_download_preflight,
            first_run_model_download,
            first_run_permission_action,
            open_first_run_permission_settings,
            refresh_first_run_runtime_proofs,
            export_first_run_proof_plan,
            recent_history,
            delete_history_session,
            export_history_session,
            play_history_audio,
            purge_history,
            get_capsule_state,
            set_live_preview,
            practice::begin_practice,
            practice::microphone_inputs,
            practice::choose_microphone,
            practice::finish_practice,
            practice::microphone_status,
            practice::pause_dictation,
            pin_listening_view,
            list_held_utterances,
            recover_held_utterance,
            discard_held_utterance,
            list_personal_lexicon,
            upsert_personal_lexicon_entry,
            delete_personal_lexicon_entry,
            get_system_doctor_report,
            export_redacted_diagnostics,
            evaluate_conductor_proposal,
            record_conductor_decision,
            list_conductor_audit_log,
            set_ephemeral_wal,
            set_unknown_focus_policy,
            set_history_retention_days
        ])
        .setup(|app| {
            #[cfg(desktop)]
            {
                use tauri::Manager;

                let snapshot = app.state::<RuntimeSnapshot>();
                match app.path().app_data_dir() {
                    Ok(app_data_dir) => {
                        // Take ownership before sweeping practice audio, recovering
                        // interrupted sessions, or registering any hotkey.
                        let owner = match history::DesktopOwner::acquire(&app_data_dir) {
                            Ok(owner) => owner,
                            Err(error) => {
                                eprintln!("{} could not own this profile. Check for a running copy or a storage error: {error}", settings::APP_NAME);
                                std::process::exit(1);
                            }
                        };
                        app.manage(owner);
                        practice::sweep(&app_data_dir);
                        if let Err(err) = snapshot.refresh_models_from_app_data(&app_data_dir) {
                            snapshot.mark_model_readiness_failed("Could not read settings or check the model.".to_string());
                            eprintln!("{} settings load failed: {err}", settings::APP_NAME);
                        }
                        // Only repair orphaned recordings before the first hotkey can open a WAV.
                        // A read or export during dictation must never finalize the writer's file.
                        if let Ok(mut store) = history::HistoryStore::open(&app_data_dir) {
                            if let Err(err) = recover_history_audio(&mut store, &app_data_dir) {
                                eprintln!("{} audio recovery failed: {err}", settings::APP_NAME);
                            }
                        }
                        spawn_background_retention_sweeper(app.handle().clone(), app_data_dir);
                    }
                    Err(err) => {
                        eprintln!("{} data directory unavailable: {err}", settings::APP_NAME);
                        std::process::exit(1);
                    }
                }

                if let Err(err) = install_global_hotkey(app) {
                    app.state::<RuntimeSnapshot>()
                        .mark_hotkey_registration_failed(err.to_string());
                    eprintln!("Kaydence global hotkey disabled: {err}");
                }
                spawn_background_asr_idle_sweeper(app.handle().clone());

                install_tray(app)?;
            }
            Ok(())
        })
        .build(tauri::generate_context!())
        .unwrap_or_else(|err| {
            eprintln!("{} failed to start: {err}", settings::APP_NAME);
            std::process::exit(1);
        });

    #[cfg(desktop)]
    app.run(move |app, event| match event {
        tauri::RunEvent::WindowEvent {
            label,
            event: tauri::WindowEvent::CloseRequested { api, .. },
            ..
        } if label == MAIN_WINDOW_LABEL => {
            practice::abort(&app.state::<HotkeyRuntimeHandle>());
            intercept_main_window_close(app, &lifecycle, &api);
        }
        tauri::RunEvent::ExitRequested { code, api, .. }
            if lifecycle.should_keep_running_after_exit_request(code) =>
        {
            api.prevent_exit();
        }
        // A close-to-tray request must keep the warm engine. Only run
        // after the event loop commits to terminating the application.
        tauri::RunEvent::Exit => {
            practice::abort(&app.state::<HotkeyRuntimeHandle>());
            #[cfg(target_os = "macos")]
            app.state::<HotkeyRuntimeHandle>().release_asr_on_exit();
        }
        #[cfg(target_os = "macos")]
        tauri::RunEvent::Reopen {
            has_visible_windows: false,
            ..
        } => {
            if let Err(err) = open_main_window(app) {
                eprintln!("{} window reopen failed: {err}", settings::APP_NAME);
            }
        }
        _ => {}
    });

    #[cfg(not(desktop))]
    app.run(|_, _| {});
}

#[cfg(all(test, desktop))]
mod tests {
    use super::*;
    use crate::events::{CleanupDial, HoldReason, InjectMethod};
    use sha2::{Digest, Sha256};
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    #[test]
    fn user_window_close_is_a_one_shot_background_transition() {
        let lifecycle = DesktopLifecycle::default();

        lifecycle.mark_window_close();
        assert!(lifecycle.should_keep_running_after_exit_request(None));
        assert!(!lifecycle.should_keep_running_after_exit_request(None));
    }

    #[test]
    fn explicit_quit_and_failed_close_are_not_intercepted() {
        let lifecycle = DesktopLifecycle::default();

        lifecycle.mark_window_close();
        assert!(!lifecycle.should_keep_running_after_exit_request(Some(0)));

        lifecycle.mark_window_close();
        lifecycle.cancel_window_close();
        assert!(!lifecycle.should_keep_running_after_exit_request(None));
    }

    #[test]
    fn open_action_recreates_only_a_missing_cockpit() {
        assert_eq!(
            main_window_open_action(true),
            MainWindowOpenAction::FocusExisting
        );
        assert_eq!(
            main_window_open_action(false),
            MainWindowOpenAction::CreateFromConfig
        );
    }

    fn tmp() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "kaydence-hotkey-runtime-test-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn detected_app() -> events::AppRef {
        events::AppRef {
            id: "com.example.editor".to_string(),
            name: "Example Editor".to_string(),
        }
    }

    fn other_app() -> events::AppRef {
        events::AppRef {
            id: "com.example.mail".to_string(),
            name: "Example Mail".to_string(),
        }
    }

    fn session_target(app: events::AppRef, cleanup_dial: CleanupDial) -> profiles::SessionTarget {
        profiles::SessionTarget {
            app: app.clone(),
            profile: profiles::AppProfile::user_edited(
                "test-profile",
                "Test Profile",
                vec![app.id.clone()],
                cleanup_dial,
            ),
            source: profiles::TargetSource::Detected,
        }
    }

    struct QueueTargetResolver {
        targets: VecDeque<profiles::SessionTarget>,
        last: profiles::SessionTarget,
    }

    impl QueueTargetResolver {
        fn new(targets: Vec<profiles::SessionTarget>) -> Self {
            let last = targets
                .last()
                .expect("queue target resolver needs at least one target")
                .clone();
            Self {
                targets: targets.into(),
                last,
            }
        }
    }

    impl profiles::ResolveSessionTarget for QueueTargetResolver {
        fn resolve_session_target(&mut self) -> profiles::SessionTarget {
            if let Some(target) = self.targets.pop_front() {
                self.last = target.clone();
                target
            } else {
                self.last.clone()
            }
        }
    }

    struct ScriptedProcessor {
        cleanup_dial: CleanupDial,
        seen_dials: Arc<Mutex<Vec<CleanupDial>>>,
    }

    struct WarmupProcessor {
        calls: Arc<Mutex<u32>>,
    }

    impl ScriptedProcessor {
        fn new(seen_dials: Arc<Mutex<Vec<CleanupDial>>>) -> Self {
            Self {
                cleanup_dial: CleanupDial::Light,
                seen_dials,
            }
        }
    }

    impl pipeline::CaptureProcessor for ScriptedProcessor {
        fn set_cleanup_dial(&mut self, cleanup_dial: CleanupDial) {
            self.cleanup_dial = cleanup_dial;
            self.seen_dials.lock().unwrap().push(cleanup_dial);
        }

        fn process_capture(
            &mut self,
            summary: &audio::CaptureSessionSummary,
        ) -> Result<Vec<events::SessionEvent>, pipeline::PipelineError> {
            let mut events = vec![
                summary.audio_persisted_event(),
                events::SessionEvent::RawFinal {
                    id: summary.id,
                    text: "um hello captain".to_string(),
                },
            ];
            if self.cleanup_dial != CleanupDial::Raw {
                events.push(events::SessionEvent::CleanFinal {
                    id: summary.id,
                    text: "Hello captain.".to_string(),
                    dial: self.cleanup_dial,
                });
            }
            Ok(events)
        }
    }

    impl pipeline::CaptureProcessor for WarmupProcessor {
        fn warm_up(&mut self) -> Result<Option<engine::EngineLane>, pipeline::PipelineError> {
            *self.calls.lock().unwrap() += 1;
            Ok(Some(engine::EngineLane::LocalGpu))
        }

        fn set_cleanup_dial(&mut self, _cleanup_dial: CleanupDial) {}

        fn process_capture(
            &mut self,
            summary: &audio::CaptureSessionSummary,
        ) -> Result<Vec<events::SessionEvent>, pipeline::PipelineError> {
            Ok(vec![summary.audio_persisted_event()])
        }
    }

    struct TestInjector {
        caps: inject::InjectorCaps,
        field: inject::FieldKind,
        delivered: Arc<Mutex<Vec<String>>>,
    }

    impl TestInjector {
        fn no_target() -> Self {
            Self {
                caps: inject::InjectorCaps {
                    native_text_insert: false,
                    keystroke: inject::KeystrokeChannel::None,
                    clipboard: false,
                },
                field: inject::FieldKind::NoTarget,
                delivered: Arc::new(Mutex::new(Vec::new())),
            }
        }

        fn native(delivered: Arc<Mutex<Vec<String>>>) -> Self {
            Self {
                caps: inject::InjectorCaps {
                    native_text_insert: true,
                    keystroke: inject::KeystrokeChannel::None,
                    clipboard: false,
                },
                field: inject::FieldKind::Editable,
                delivered,
            }
        }
    }

    impl inject::TextInjector for TestInjector {
        fn capture_window(&self) -> inject::WindowBinding {
            inject::WindowBinding::test_window()
        }
        fn caps(&self) -> inject::InjectorCaps {
            self.caps
        }

        fn focused_field(&self) -> inject::FieldKind {
            self.field
        }

        fn insert_native(&mut self, text: &str) -> Result<(), inject::InjectError> {
            self.delivered.lock().unwrap().push(text.to_string());
            Ok(())
        }

        fn synth_text(&mut self, text: &str) -> Result<(), inject::InjectError> {
            self.delivered.lock().unwrap().push(text.to_string());
            Ok(())
        }
    }

    fn matching_profiles(cleanup_dial: CleanupDial) -> profiles::ProfileStore {
        let app = detected_app();
        profiles::ProfileStore::with_profiles(vec![profiles::AppProfile::user_edited(
            "example-editor",
            "Example Editor",
            vec![app.id],
            cleanup_dial,
        )])
    }

    fn sha256_for(bytes: &[u8]) -> String {
        let mut hasher = Sha256::new();
        hasher.update(bytes);
        hasher
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    fn first_run_registry_json(asr_hash: &str, vad_hash: &str) -> String {
        format!(
            r#"{{
              "schema_version": 1,
              "models": [
                {{
                  "id": "fixture-asr",
                  "task": "asr",
                  "lane": "cpu",
                  "runtime": "onnxruntime",
                  "file": "fixture-asr.onnx",
                  "sha256": "{asr_hash}",
                  "size_mb": 1,
                  "license": "Apache-2.0",
                  "min_hw": "any",
                  "recommended": true,
                  "sources": ["https\u003A//models.example.test/fixture-asr.onnx"]
                }},
                {{
                  "id": "fixture-vad",
                  "task": "vad",
                  "runtime": "onnxruntime",
                  "file": "fixture-vad.onnx",
                  "sha256": "{vad_hash}",
                  "size_mb": 1,
                  "license": "MIT",
                  "min_hw": "any",
                  "recommended": true,
                  "sources": ["https\u003A//models.example.test/fixture-vad.onnx"]
                }}
              ]
            }}"#
        )
    }

    fn selectable_asr_registry_json() -> String {
        r#"{
          "schema_version": 1,
          "models": [
            {
              "id": "fixture-asr",
              "task": "asr",
              "lane": "cpu",
              "runtime": "onnxruntime",
              "file": "fixture-asr.onnx",
              "sha256": "TODO",
              "size_mb": 1,
              "license": "Apache-2.0",
              "min_hw": "any",
              "recommended": true
            },
            {
              "id": "fixture-gpu",
              "task": "asr",
              "lane": "gpu",
              "runtime": "whisper.cpp",
              "file": "fixture-gpu.bin",
              "sha256": "TODO",
              "size_mb": 2,
              "license": "MIT",
              "min_hw": "metal_or_dgpu",
              "recommended": true
            },
            {
              "id": "fixture-vad",
              "task": "vad",
              "runtime": "onnxruntime",
              "file": "fixture-vad.onnx",
              "sha256": "TODO",
              "size_mb": 1,
              "license": "MIT",
              "min_hw": "any",
              "recommended": true
            }
          ]
        }"#
        .to_string()
    }

    fn write_first_run_registry(
        app_data: &std::path::Path,
        asr_hash: &str,
        vad_hash: &str,
    ) -> std::path::PathBuf {
        let registry_dir = app_data.join("registry");
        std::fs::create_dir_all(&registry_dir).unwrap();
        let registry_path = registry_dir.join("registry.json");
        std::fs::write(&registry_path, first_run_registry_json(asr_hash, vad_hash)).unwrap();
        registry_path
    }

    fn write_selectable_asr_registry(app_data: &std::path::Path) -> std::path::PathBuf {
        let registry_dir = app_data.join("registry");
        std::fs::create_dir_all(&registry_dir).unwrap();
        let registry_path = registry_dir.join("registry.json");
        std::fs::write(&registry_path, selectable_asr_registry_json()).unwrap();
        registry_path
    }

    fn write_ready_selectable_asr_registry(app_data: &std::path::Path) -> std::path::PathBuf {
        let mut registry: serde_json::Value =
            serde_json::from_str(&selectable_asr_registry_json()).unwrap();
        for model in registry["models"].as_array_mut().unwrap() {
            model["sha256"] = match model["id"].as_str().unwrap() {
                "fixture-asr" => sha256_for(b"cpu").into(),
                "fixture-gpu" => sha256_for(b"gpu").into(),
                "fixture-vad" => sha256_for(b"vad").into(),
                id => panic!("unexpected fixture model: {id}"),
            };
        }
        let registry_dir = app_data.join("registry");
        std::fs::create_dir_all(&registry_dir).unwrap();
        let registry_path = registry_dir.join("registry.json");
        std::fs::write(
            &registry_path,
            serde_json::to_vec_pretty(&registry).unwrap(),
        )
        .unwrap();
        registry_path
    }

    #[test]
    fn doctor_shows_the_active_fallback_but_preserves_the_saved_choice() {
        use hotkeys::control::CompositorHotkey;
        let state = RuntimeSnapshot::default();
        let runtime = HotkeyRuntimeHandle::default();
        runtime.set_primary_shortcut(shortcut_from_binding("F13").unwrap());
        runtime.report_registration(&state, CompositorHotkey::NotApplicable);
        let report = runtime.diagnostic_snapshot(&state);
        assert_eq!(report.settings.hotkey.primary_binding, "F13");
        assert!(report.settings.first_run.hotkey_registered);
        assert_eq!(
            state.snapshot().settings.hotkey.primary_binding,
            settings::DEFAULT_HOTKEY_BINDING
        );
        runtime.report_registration(&state, CompositorHotkey::Bound);
        assert!(!state.snapshot().settings.first_run.hotkey_registered);
        runtime
            .control_ready
            .store(true, std::sync::atomic::Ordering::Release);
        runtime.report_registration(&state, CompositorHotkey::Bound);
        assert!(state.snapshot().settings.first_run.hotkey_registered);
        runtime.report_registration(&state, CompositorHotkey::NotBound);
        assert!(!state.snapshot().settings.first_run.hotkey_registered);
    }

    #[test]
    fn runtime_snapshot_reflects_hotkey_registration_success() {
        let state = RuntimeSnapshot::default();

        assert!(!state.snapshot().settings.first_run.hotkey_registered);
        state.mark_hotkey_registered();

        let snapshot = state.snapshot();
        assert!(snapshot.settings.first_run.hotkey_registered);
        assert_eq!(snapshot.settings.first_run.hotkey_registration_error, None);
    }

    #[test]
    fn runtime_snapshot_marks_input_permission_ready_from_hotkey_event() {
        let state = RuntimeSnapshot::default();

        assert!(!state.snapshot().settings.first_run.input_permission_ready);
        state.mark_input_permission_ready();

        let first_run = state.snapshot().settings.first_run;
        assert!(first_run.input_permission_ready);
        if cfg!(target_os = "macos") {
            let input_monitoring = first_run
                .permission_requirements
                .iter()
                .find(|requirement| requirement.id == "input_monitoring")
                .unwrap();
            assert_eq!(
                input_monitoring.state,
                settings::FirstRunPermissionState::Ready
            );
            assert!(input_monitoring.detail.contains("OS event stream"));
        }
    }

    #[test]
    fn runtime_snapshot_marks_microphone_permission_ready_from_audio_proof() {
        let state = RuntimeSnapshot::default();

        assert!(
            !state
                .snapshot()
                .settings
                .first_run
                .microphone_permission_ready
        );
        state.mark_microphone_permission_ready();

        let first_run = state.snapshot().settings.first_run;
        assert!(first_run.microphone_permission_ready);
        let microphone = first_run
            .permission_requirements
            .iter()
            .find(|requirement| requirement.id == "microphone")
            .unwrap();
        assert_eq!(microphone.state, settings::FirstRunPermissionState::Ready);
        assert!(microphone.detail.contains("persisted local audio"));
    }

    #[test]
    fn runtime_snapshot_marks_single_permission_requirement_from_platform_proof() {
        let state = RuntimeSnapshot::default();

        let marked = state.mark_permission_requirement_ready(
            "accessibility",
            "Runtime proof observed: macOS Accessibility preflight trusts this Kaydence process.",
            "No action needed; Accessibility proof is recorded for this runtime.",
        );

        if cfg!(target_os = "macos") {
            assert!(marked);
            let first_run = state.snapshot().settings.first_run;
            let accessibility = first_run
                .permission_requirements
                .iter()
                .find(|requirement| requirement.id == "accessibility")
                .unwrap();
            assert_eq!(
                accessibility.state,
                settings::FirstRunPermissionState::Ready
            );
            assert!(accessibility.detail.contains("Accessibility preflight"));
            let microphone = first_run
                .permission_requirements
                .iter()
                .find(|requirement| requirement.id == "microphone")
                .unwrap();
            assert_ne!(microphone.state, settings::FirstRunPermissionState::Ready);
            assert!(!first_run.ready_to_dictate());
        } else {
            assert!(!marked);
        }
    }

    #[test]
    fn platform_permission_proofs_update_only_reported_requirements() {
        let state = RuntimeSnapshot::default();

        apply_platform_permission_proofs_to_snapshot(
            &state,
            &[inject::PlatformPermissionProof {
                requirement_id: "accessibility",
                detail: "Runtime proof observed: test platform proof.",
                action: "No action needed; test proof recorded.",
            }],
        );

        if cfg!(target_os = "macos") {
            let first_run = state.snapshot().settings.first_run;
            let accessibility = first_run
                .permission_requirements
                .iter()
                .find(|requirement| requirement.id == "accessibility")
                .unwrap();
            assert_eq!(
                accessibility.state,
                settings::FirstRunPermissionState::Ready
            );
            assert!(accessibility.detail.contains("test platform proof"));
            assert!(!first_run.input_permission_ready);
            assert!(!first_run.microphone_permission_ready);
        }
    }

    #[test]
    fn platform_permission_input_monitoring_proof_updates_input_readiness_only() {
        let state = RuntimeSnapshot::default();

        apply_platform_permission_proofs_to_snapshot(
            &state,
            &[inject::PlatformPermissionProof {
                requirement_id: "input_monitoring",
                detail: "Runtime proof observed: macOS Input Monitoring preflight grants listen-event access.",
                action: "No action needed; Input Monitoring proof is recorded.",
            }],
        );

        if cfg!(target_os = "macos") {
            let first_run = state.snapshot().settings.first_run;
            let input_monitoring = first_run
                .permission_requirements
                .iter()
                .find(|requirement| requirement.id == "input_monitoring")
                .unwrap();
            assert_eq!(
                input_monitoring.state,
                settings::FirstRunPermissionState::Ready
            );
            assert!(input_monitoring
                .detail
                .contains("Input Monitoring preflight"));
            assert!(first_run.input_permission_ready);
            assert!(!first_run.microphone_permission_ready);
            assert!(!first_run.ready_to_dictate());
        } else {
            let first_run = state.snapshot().settings.first_run;
            assert!(!first_run.input_permission_ready);
            assert!(!first_run.microphone_permission_ready);
        }
    }

    #[test]
    fn runtime_snapshot_records_hotkey_registration_failure() {
        let state = RuntimeSnapshot::default();
        state.mark_hotkey_registered();
        state.mark_hotkey_registration_failed("shortcut already registered".to_string());

        let snapshot = state.snapshot();
        assert!(!snapshot.settings.first_run.hotkey_registered);
        assert_eq!(
            snapshot.settings.first_run.hotkey_registration_error,
            Some("shortcut already registered".to_string())
        );
    }

    #[test]
    fn runtime_snapshot_persists_first_dictation_completion() {
        let app_data = tmp();
        let state = RuntimeSnapshot::default();
        state.set_settings_store(&app_data);

        let snapshot = state.mark_first_dictation_completed().unwrap();

        assert!(snapshot.settings.first_run.first_dictation_completed);
        assert!(snapshot.settings.first_run.delivery_observed);
        assert!(snapshot.settings.first_run.microphone_permission_ready);
        assert!(snapshot.settings.first_run.input_permission_ready);
        assert!(
            settings::SettingsStore::new(&app_data)
                .load()
                .unwrap()
                .first_dictation_completed
        );
        assert!(settings::SettingsStore::new(&app_data)
            .load()
            .unwrap()
            .first_dictation_completed_at_ms
            .is_some());

        let rehydrated = RuntimeSnapshot::default();
        rehydrated.set_settings_store(&app_data);
        rehydrated.apply_persisted_user_settings().unwrap();
        let fresh = rehydrated.snapshot().settings.first_run;
        assert!(!fresh.delivery_observed);
        assert!(!fresh.microphone_permission_ready);
        assert!(!fresh.input_permission_ready);
        assert!(
            rehydrated
                .snapshot()
                .settings
                .first_run
                .first_dictation_completed
        );
        assert!(rehydrated
            .snapshot()
            .settings
            .first_run
            .setup_timing
            .completed_at_ms
            .is_some());
        let _ = std::fs::remove_dir_all(app_data);
    }

    #[test]
    fn runtime_snapshot_starts_first_run_setup_timer_once() {
        let app_data = tmp();
        let state = RuntimeSnapshot::default();
        state.set_settings_store(&app_data);

        state.ensure_first_run_started_at(1_000).unwrap();
        state.ensure_first_run_started_at(2_000).unwrap();

        let persisted = settings::SettingsStore::new(&app_data).load().unwrap();
        assert_eq!(persisted.first_run_started_at_ms, Some(1_000));
        assert_eq!(
            state
                .snapshot()
                .settings
                .first_run
                .setup_timing
                .started_at_ms,
            Some(1_000)
        );
        assert_eq!(
            state.snapshot().settings.first_run.setup_timing.target_ms,
            settings::FIRST_RUN_SETUP_TARGET_MS
        );
        let _ = std::fs::remove_dir_all(app_data);
    }

    #[test]
    fn runtime_snapshot_times_first_dictation_completion_against_sixty_seconds() {
        let app_data = tmp();
        let state = RuntimeSnapshot::default();
        state.set_settings_store(&app_data);
        state.ensure_first_run_started_at(1_000).unwrap();

        let snapshot = state.mark_first_dictation_completed_at(60_500).unwrap();
        let timing = snapshot.settings.first_run.setup_timing;

        assert_eq!(timing.started_at_ms, Some(1_000));
        assert_eq!(timing.completed_at_ms, Some(60_500));
        assert_eq!(timing.elapsed_ms, Some(59_500));
        assert_eq!(timing.within_target, Some(true));

        let persisted = settings::SettingsStore::new(&app_data).load().unwrap();
        assert_eq!(persisted.first_run_started_at_ms, Some(1_000));
        assert_eq!(persisted.first_dictation_completed_at_ms, Some(60_500));
        let _ = std::fs::remove_dir_all(app_data);
    }

    #[test]
    fn first_run_proof_export_writes_json_under_app_data() {
        let app_data = tmp();
        let state = RuntimeSnapshot::default();
        state.mark_hotkey_registered();

        let outcome =
            export_first_run_proof_plan_to_app_data(&state.snapshot(), &app_data, 42_4242).unwrap();

        assert!(outcome.exported);
        assert!(outcome.item_count >= 3);
        let json_path = std::path::PathBuf::from(outcome.json_path.unwrap());
        assert_eq!(
            json_path,
            app_data
                .join(history::EXPORTS_DIR)
                .join("first-run-proof-plan.json")
        );
        assert!(json_path.exists());

        let exported: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&json_path).unwrap()).unwrap();
        assert_eq!(
            exported["schema_version"].as_u64(),
            Some(u64::from(settings::FIRST_RUN_PROOF_PLAN_SCHEMA_VERSION))
        );
        assert_eq!(exported["generated_at_ms"].as_u64(), Some(42_4242));
        assert_eq!(exported["app_name"].as_str(), Some(settings::APP_NAME));
        assert!(exported["next_step"]["kind"].is_string());
        assert!(exported["asr_runtime"]["state"].is_string());
        assert_eq!(
            exported["proof_items"].as_array().unwrap().len(),
            outcome.item_count
        );
        assert!(exported["proof_items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["id"] == "next_step"));
        let _ = std::fs::remove_dir_all(app_data);
    }

    #[test]
    fn runtime_snapshot_blocks_placeholder_model_checksums() {
        let app_data = tmp();
        let registry_path = write_first_run_registry(&app_data, "TODO", "TODO");
        let state = RuntimeSnapshot::default();

        state.refresh_model_readiness(&registry_path, &app_data.join("models"));

        let first_run = state.snapshot().settings.first_run;
        assert!(!first_run.model_ready);
        assert_eq!(
            first_run.model_readiness_error,
            Some(
                "Model registry needs verified metadata, checksums, or artifact repair".to_string()
            )
        );
        // Keep diagnostics on the candidate, without silently selecting it.
        assert!(first_run.required_models.is_empty());
        assert!(first_run.recommended_asr_model_id.is_none());
        assert!(first_run.selected_asr_model_id.is_none());
        assert_eq!(first_run.asr_candidates.len(), 1);
        let blocked = &first_run.asr_candidates[0];
        assert_eq!(blocked.id, "fixture-asr");
        assert_eq!(blocked.state, settings::FirstRunModelState::Blocked);
        assert!(!blocked.selected);
        assert!(blocked.recommendation.is_none());
        let _ = std::fs::remove_dir_all(app_data);
    }

    #[test]
    fn runtime_snapshot_reports_missing_first_run_models() {
        let app_data = tmp();
        let registry_path =
            write_first_run_registry(&app_data, &sha256_for(b"asr"), &sha256_for(b"vad"));
        let state = RuntimeSnapshot::default();

        state.refresh_model_readiness(&registry_path, &app_data.join("models"));

        let first_run = state.snapshot().settings.first_run;
        assert!(!first_run.model_ready);
        assert_eq!(first_run.model_readiness_error, None);
        assert!(first_run
            .required_models
            .iter()
            .all(|model| model.state == settings::FirstRunModelState::Missing));
        assert!(first_run
            .required_models
            .iter()
            .all(|model| model.download_available
                && model.download_size_mb == Some(1)
                && model.download_source_count == 1));
        assert!(first_run
            .asr_candidates
            .iter()
            .all(|model| model.state == settings::FirstRunModelState::Missing));
        assert!(first_run
            .asr_candidates
            .iter()
            .all(|model| model.download_available
                && model.download_size_mb == Some(1)
                && model.download_source_count == 1));
        assert_eq!(
            first_run.asr_runtime.state,
            settings::FirstRunAsrRuntimeState::Blocked
        );
        assert_eq!(
            first_run.asr_runtime.selected_model_id.as_deref(),
            Some("fixture-asr")
        );
        assert!(first_run
            .asr_runtime
            .detail
            .contains("selected artifact is missing"));
        let _ = std::fs::remove_dir_all(app_data);
    }

    #[test]
    fn model_download_preflight_exposes_reviewed_plan_without_fetching() {
        let app_data = tmp();
        let registry_path =
            write_first_run_registry(&app_data, &sha256_for(b"asr"), &sha256_for(b"vad"));
        let state = RuntimeSnapshot::default();
        state.refresh_model_readiness(&registry_path, &app_data.join("models"));

        let preflight = state
            .model_download_preflight(&registry_path, &app_data, "fixture-asr")
            .unwrap();

        assert_eq!(preflight.model_id, "fixture-asr");
        assert_eq!(preflight.state, settings::FirstRunModelState::Missing);
        assert_eq!(preflight.download_enabled, cfg!(feature = "model-download"));
        assert!(preflight.available);
        assert_eq!(preflight.size_mb, Some(1));
        assert_eq!(preflight.source_count, 1);
        let expected_destination = app_data.join("models").join("fixture-asr.onnx");
        assert_eq!(
            preflight.destination_path.as_deref().map(PathBuf::from),
            Some(expected_destination.clone())
        );
        let expected_hash = sha256_for(b"asr");
        assert_eq!(
            preflight.expected_sha256.as_deref(),
            Some(expected_hash.as_str())
        );
        assert_eq!(
            preflight.sources,
            vec![format!(
                "{}models.example.test/fixture-asr.onnx",
                concat!("https", "://")
            )]
        );
        assert!(preflight.blocked_reason.is_none());
        assert!(preflight
            .proof_requirement
            .contains("post-fetch verification"));
        assert!(!expected_destination.exists());
        let _ = std::fs::remove_dir_all(app_data);
    }

    #[test]
    fn model_download_preflight_blocks_placeholder_metadata() {
        let app_data = tmp();
        let registry_path = write_first_run_registry(&app_data, "TODO", "TODO");
        let state = RuntimeSnapshot::default();
        state.refresh_model_readiness(&registry_path, &app_data.join("models"));

        let preflight = state
            .model_download_preflight(&registry_path, &app_data, "fixture-asr")
            .unwrap();

        assert_eq!(preflight.model_id, "fixture-asr");
        assert_eq!(preflight.state, settings::FirstRunModelState::Blocked);
        assert!(!preflight.available);
        assert_eq!(preflight.destination_path, None);
        assert_eq!(preflight.expected_sha256, None);
        assert_eq!(preflight.source_count, 0);
        assert!(preflight.sources.is_empty());
        assert!(preflight
            .blocked_reason
            .as_deref()
            .is_some_and(|reason| reason.contains("usable sha256")));
        assert!(preflight.operator_action.contains("models/registry.json"));
        let _ = std::fs::remove_dir_all(app_data);
    }

    #[test]
    fn runtime_snapshot_rechecks_models_after_artifact_install() {
        let app_data = tmp();
        let registry_path =
            write_first_run_registry(&app_data, &sha256_for(b"asr"), &sha256_for(b"vad"));
        let state = RuntimeSnapshot::default();

        let initial = state.refresh_models(&registry_path, &app_data).unwrap();

        assert!(!initial.settings.first_run.model_ready);
        assert!(initial
            .settings
            .first_run
            .required_models
            .iter()
            .all(|model| model.state == settings::FirstRunModelState::Missing));

        let models_dir = app_data.join("models");
        std::fs::create_dir_all(&models_dir).unwrap();
        std::fs::write(models_dir.join("fixture-asr.onnx"), b"asr").unwrap();

        let refreshed = state.refresh_models(&registry_path, &app_data).unwrap();

        assert!(refreshed.settings.first_run.model_ready);
        assert_eq!(refreshed.settings.first_run.model_readiness_error, None);
        assert!(refreshed
            .settings
            .first_run
            .required_models
            .iter()
            .all(|model| model.state == settings::FirstRunModelState::Ready));
        assert!(state.snapshot().settings.first_run.model_ready);
        let _ = std::fs::remove_dir_all(app_data);
    }

    #[test]
    fn runtime_snapshot_installs_reviewed_model_artifacts() {
        let app_data = tmp();
        let source_dir = tmp();
        let registry_path =
            write_first_run_registry(&app_data, &sha256_for(b"asr"), &sha256_for(b"vad"));
        let asr_source = source_dir.join("reviewed-asr.onnx");
        std::fs::write(&asr_source, b"asr").unwrap();
        let state = RuntimeSnapshot::default();

        let asr_snapshot = state
            .install_model_artifact(&registry_path, &app_data, "fixture-asr", &asr_source)
            .unwrap();

        assert!(asr_snapshot.settings.first_run.model_ready);
        assert_eq!(
            std::fs::read(app_data.join("models/fixture-asr.onnx")).unwrap(),
            b"asr"
        );
        assert_eq!(
            asr_snapshot
                .settings
                .first_run
                .required_models
                .iter()
                .find(|model| model.id == "fixture-asr")
                .unwrap()
                .state,
            settings::FirstRunModelState::Ready
        );

        assert!(asr_snapshot
            .settings
            .first_run
            .required_models
            .iter()
            .all(|model| model.state == settings::FirstRunModelState::Ready));
        let _ = std::fs::remove_dir_all(app_data);
        let _ = std::fs::remove_dir_all(source_dir);
    }

    #[test]
    fn runtime_snapshot_refuses_unreviewed_model_artifact() {
        let app_data = tmp();
        let source_dir = tmp();
        let registry_path =
            write_first_run_registry(&app_data, &sha256_for(b"asr"), &sha256_for(b"vad"));
        let source = source_dir.join("wrong-asr.onnx");
        std::fs::write(&source, b"wrong").unwrap();
        let state = RuntimeSnapshot::default();

        let err = state
            .install_model_artifact(&registry_path, &app_data, "fixture-asr", &source)
            .unwrap_err();

        assert!(matches!(
            err,
            InstallModelArtifactError::ModelRegistry(
                models::ModelRegistryError::InstallChecksumMismatch { .. }
            )
        ));
        assert!(!app_data.join("models/fixture-asr.onnx").exists());
        assert!(!state.snapshot().settings.first_run.model_ready);
        let _ = std::fs::remove_dir_all(app_data);
        let _ = std::fs::remove_dir_all(source_dir);
    }

    #[test]
    fn runtime_snapshot_blocks_missing_model_without_download_sources() {
        let app_data = tmp();
        let registry_dir = app_data.join("registry");
        std::fs::create_dir_all(&registry_dir).unwrap();
        let registry_path = registry_dir.join("registry.json");
        std::fs::write(
            &registry_path,
            format!(
                r#"{{
                  "schema_version": 1,
                  "models": [
                    {{
                      "id": "fixture-asr",
                      "task": "asr",
                      "lane": "cpu",
                      "runtime": "onnxruntime",
                      "file": "fixture-asr.onnx",
                      "sha256": "{}",
                      "size_mb": 1,
                      "license": "Apache-2.0",
                      "min_hw": "any",
                      "recommended": true,
                      "sources": ["TODO_primary"]
                    }}
                  ]
                }}"#,
                sha256_for(b"asr")
            ),
        )
        .unwrap();
        let state = RuntimeSnapshot::default();

        state.refresh_model_readiness(&registry_path, &app_data.join("models"));

        let first_run = state.snapshot().settings.first_run;
        assert!(!first_run.model_ready);
        assert_eq!(
            first_run.model_readiness_error,
            Some(
                "Model registry needs verified metadata, checksums, or artifact repair".to_string()
            )
        );
        assert_eq!(first_run.required_models.len(), 1);
        assert_eq!(
            first_run.required_models[0].state,
            settings::FirstRunModelState::Blocked
        );
        assert!(first_run.required_models[0]
            .detail
            .contains("Download unavailable"));
        assert!(!first_run.required_models[0].download_available);
        assert_eq!(first_run.required_models[0].download_size_mb, None);
        assert_eq!(first_run.required_models[0].download_source_count, 0);
        let _ = std::fs::remove_dir_all(app_data);
    }

    #[test]
    fn runtime_snapshot_marks_verified_first_run_models_ready() {
        let app_data = tmp();
        let models_dir = app_data.join("models");
        std::fs::create_dir_all(&models_dir).unwrap();
        std::fs::write(models_dir.join("fixture-asr.onnx"), b"asr").unwrap();
        let registry_path =
            write_first_run_registry(&app_data, &sha256_for(b"asr"), &sha256_for(b"vad"));
        let state = RuntimeSnapshot::default();

        state.refresh_model_readiness(&registry_path, &models_dir);

        let first_run = state.snapshot().settings.first_run;
        assert!(first_run.model_ready);
        assert_eq!(first_run.model_readiness_error, None);
        assert_eq!(first_run.required_models.len(), 1);
        assert!(first_run
            .required_models
            .iter()
            .all(|model| model.state == settings::FirstRunModelState::Ready));
        assert!(first_run.model_ready);
        assert!(first_run.asr_candidates[0].selected);
        assert_eq!(
            first_run.asr_runtime.state,
            settings::FirstRunAsrRuntimeState::VerifiedArtifact
        );
        assert_eq!(first_run.asr_runtime.artifact_size_bytes, Some(3));
        assert!(!first_run.asr_runtime.adapter_ready);
        assert!(first_run
            .asr_runtime
            .proof_requirement
            .contains("Do not claim first-dictation readiness"));

        state.mark_asr_adapter_ready(engine::EngineLane::LocalCpu);
        let warmed = state.snapshot().settings.first_run.asr_runtime;
        assert!(warmed.adapter_ready);
        assert_eq!(warmed.lane.as_deref(), Some("cpu"));
        assert!(warmed.detail.contains("loaded and warmed"));
        let _ = std::fs::remove_dir_all(app_data);
    }

    #[test]
    fn runtime_snapshot_quarantines_mismatched_first_run_model() {
        let app_data = tmp();
        let models_dir = app_data.join("models");
        std::fs::create_dir_all(&models_dir).unwrap();
        let mismatched_path = models_dir.join("fixture-asr.onnx");
        std::fs::write(&mismatched_path, b"unexpected").unwrap();
        std::fs::write(models_dir.join("fixture-vad.onnx"), b"vad").unwrap();
        let registry_path =
            write_first_run_registry(&app_data, &sha256_for(b"expected"), &sha256_for(b"vad"));
        let state = RuntimeSnapshot::default();

        state.refresh_model_readiness(&registry_path, &models_dir);

        let first_run = state.snapshot().settings.first_run;
        let asr_status = first_run
            .required_models
            .iter()
            .find(|model| model.id == "fixture-asr")
            .unwrap();
        assert_eq!(asr_status.state, settings::FirstRunModelState::Blocked);
        assert!(asr_status.detail.contains("quarantined at"));
        assert!(!mismatched_path.exists());
        assert!(models_dir.join(models::QUARANTINE_DIR_NAME).exists());
        let _ = std::fs::remove_dir_all(app_data);
    }

    #[test]
    fn os_default_asr_recommendation_beats_cpu_fallback() {
        let registry = models::ModelRegistry::from_json(
            r#"{
              "schema_version": 1,
              "models": [
                {
                  "id": "cpu-safe",
                  "task": "asr",
                  "lane": "cpu",
                  "runtime": "onnxruntime",
                  "file": "cpu.onnx",
                  "sha256": "0000000000000000000000000000000000000000000000000000000000000000",
                  "size_mb": 1,
                  "license": "Apache-2.0",
                  "min_hw": "any",
                  "recommended": true,
                  "sources": ["https:\u002f\u002fmodels.example.test/cpu.onnx"]
                },
                {
                  "id": "mac-gpu",
                  "task": "asr",
                  "lane": "gpu",
                  "runtime": "whisper.cpp",
                  "file": "gpu.bin",
                  "sha256": "1111111111111111111111111111111111111111111111111111111111111111",
                  "size_mb": 1,
                  "license": "MIT",
                  "min_hw": "metal_or_dgpu",
                  "recommended": true,
                  "default_for": ["macos"],
                  "sources": ["https:\u002f\u002fmodels.example.test/gpu.bin"]
                }
              ]
            }"#,
        )
        .unwrap();

        let recommended = first_run_asr_recommendation(&registry, "macos").unwrap();

        assert_eq!(recommended.id, "mac-gpu");
        assert_eq!(
            recommendation_reason(recommended, "macos"),
            "Recommended for this OS lane"
        );
    }

    #[test]
    fn current_registry_promotes_the_footprint_safe_model_only_on_proven_platforms() {
        let registry = models::ModelRegistry::load(&models::source_tree_registry_path()).unwrap();

        for platform in ["macos", "windows", "linux"] {
            let recommended = first_run_asr_recommendation(&registry, platform).unwrap();
            assert_eq!(recommended.id, "whisper-base-en-q5_1");
            assert_eq!(
                recommendation_reason(recommended, platform),
                "Recommended for this OS lane"
            );
        }
    }

    #[test]
    fn selecting_asr_model_updates_snapshot_and_persists_settings() {
        let app_data = tmp();
        let registry_path = write_ready_selectable_asr_registry(&app_data);
        std::fs::create_dir_all(app_data.join("models")).unwrap();
        std::fs::write(app_data.join("models/fixture-gpu.bin"), b"gpu").unwrap();
        let state = RuntimeSnapshot::default();
        state.set_settings_store(&app_data);
        state.refresh_model_readiness(&registry_path, &app_data.join("models"));

        let snapshot = state.select_asr_model("fixture-gpu").unwrap();

        let first_run = snapshot.settings.first_run;
        assert_eq!(
            first_run.selected_asr_model_id.as_deref(),
            Some("fixture-gpu")
        );
        assert!(first_run
            .asr_candidates
            .iter()
            .any(|candidate| candidate.id == "fixture-gpu" && candidate.selected));
        assert_eq!(
            first_run.asr_runtime.selected_model_id.as_deref(),
            Some("fixture-gpu")
        );
        assert_eq!(
            first_run.asr_runtime.state,
            settings::FirstRunAsrRuntimeState::Pending
        );
        let expected_lane = if cfg!(all(target_os = "macos", feature = "asr-whisper-metal")) {
            "gpu"
        } else {
            "cpu"
        };
        assert_eq!(first_run.asr_runtime.lane.as_deref(), Some(expected_lane));
        assert!(first_run.asr_candidates.iter().any(|candidate| {
            candidate.id == "fixture-gpu" && candidate.lane.as_deref() == Some(expected_lane)
        }));
        let preflight = state
            .model_download_preflight(&registry_path, &app_data, "fixture-gpu")
            .unwrap();
        assert_eq!(preflight.lane.as_deref(), Some(expected_lane));
        assert!(first_run
            .asr_candidates
            .iter()
            .any(|candidate| candidate.id == "fixture-asr" && !candidate.selected));
        assert_eq!(
            settings::SettingsStore::new(&app_data)
                .load()
                .unwrap()
                .selected_asr_model_id
                .as_deref(),
            Some("fixture-gpu")
        );
        let _ = std::fs::remove_dir_all(app_data);
    }

    #[test]
    fn persisted_asr_selection_applies_after_model_refresh() {
        let app_data = tmp();
        let registry_path = write_ready_selectable_asr_registry(&app_data);
        let store = settings::SettingsStore::new(&app_data);
        store
            .save(&settings::UserSettingsFile {
                selected_asr_model_id: Some("fixture-gpu".to_string()),
                ..settings::UserSettingsFile::default()
            })
            .unwrap();
        let models_dir = app_data.join("models");
        std::fs::create_dir_all(&models_dir).unwrap();
        std::fs::write(models_dir.join("fixture-gpu.bin"), b"gpu").unwrap();
        let state = RuntimeSnapshot::default();

        let snapshot = state.refresh_models(&registry_path, &app_data).unwrap();

        let first_run = snapshot.settings.first_run;
        assert_eq!(
            first_run.selected_asr_model_id.as_deref(),
            Some("fixture-gpu")
        );
        assert!(first_run
            .asr_candidates
            .iter()
            .any(|candidate| candidate.id == "fixture-gpu" && candidate.selected));
        assert!(first_run.model_ready);
        assert_eq!(first_run.required_models.len(), 1);
        assert_eq!(first_run.required_models[0].id, "fixture-gpu");
        assert_eq!(
            first_run.required_models[0].state,
            settings::FirstRunModelState::Ready
        );
        let expected_lane = if cfg!(all(target_os = "macos", feature = "asr-whisper-metal")) {
            "gpu"
        } else {
            "cpu"
        };
        assert_eq!(
            first_run.asr_runtime.state,
            settings::FirstRunAsrRuntimeState::VerifiedArtifact
        );
        assert_eq!(first_run.asr_runtime.lane.as_deref(), Some(expected_lane));
        assert_eq!(
            first_run.required_models[0].lane.as_deref(),
            Some(expected_lane)
        );
        let _ = std::fs::remove_dir_all(app_data);
    }

    #[test]
    fn persisted_hotkey_mode_applies_after_settings_load() {
        let app_data = tmp();
        let store = settings::SettingsStore::new(&app_data);
        store
            .save(&settings::UserSettingsFile {
                hotkey_mode: Some(settings::HotkeyModeSetting::Toggle),
                ..settings::UserSettingsFile::default()
            })
            .unwrap();
        let state = RuntimeSnapshot::default();
        state.set_settings_store(&app_data);

        state.apply_persisted_user_settings().unwrap();

        assert_eq!(
            state.snapshot().settings.hotkey.mode,
            settings::HotkeyModeSetting::Toggle
        );
        let _ = std::fs::remove_dir_all(app_data);
    }

    #[test]
    fn persisted_hotkey_binding_applies_after_settings_load() {
        let app_data = tmp();
        let store = settings::SettingsStore::new(&app_data);
        store
            .save(&settings::UserSettingsFile {
                hotkey_primary_binding: Some("Ctrl + Space".to_string()),
                ..settings::UserSettingsFile::default()
            })
            .unwrap();
        let state = RuntimeSnapshot::default();
        state.set_settings_store(&app_data);

        state.apply_persisted_user_settings().unwrap();

        assert_eq!(
            state.snapshot().settings.hotkey.primary_binding,
            "Control+Space"
        );
        let _ = std::fs::remove_dir_all(app_data);
    }

    #[test]
    fn persisted_cleanup_dial_applies_after_settings_load() {
        let app_data = tmp();
        let store = settings::SettingsStore::new(&app_data);
        store
            .save(&settings::UserSettingsFile {
                cleanup_default_dial: Some(CleanupDial::Full),
                ..settings::UserSettingsFile::default()
            })
            .unwrap();
        let state = RuntimeSnapshot::default();
        state.set_settings_store(&app_data);

        state.apply_persisted_user_settings().unwrap();

        assert_eq!(
            state.snapshot().settings.cleanup.default_dial,
            CleanupDial::Full
        );
        let _ = std::fs::remove_dir_all(app_data);
    }

    #[test]
    fn hotkey_binding_persistence_normalizes_recommended_values() {
        let app_data = tmp();
        let store = settings::SettingsStore::new(&app_data);

        RuntimeSnapshot::persist_hotkey_binding(&store, "right-option").unwrap();

        assert_eq!(
            store.load().unwrap().hotkey_primary_binding.as_deref(),
            Some(settings::DEFAULT_HOTKEY_BINDING)
        );
        let _ = std::fs::remove_dir_all(app_data);
    }

    #[test]
    fn shortcut_mapping_accepts_recommended_bindings_only() {
        assert_eq!(
            shortcut_from_binding("RightAlt").unwrap(),
            shortcut_from_binding("right-option").unwrap()
        );
        assert_eq!(
            shortcut_from_binding("Ctrl + Space").unwrap(),
            shortcut_from_binding("Control+Space").unwrap()
        );
        assert!(shortcut_from_binding("F13").is_ok());
        assert!(shortcut_from_binding("F14").is_ok());
        assert!(shortcut_from_binding("Shift+F13").is_ok());
        assert!(matches!(
            shortcut_from_binding("CapsLock"),
            Err(settings::SettingsError::InvalidHotkeyBinding(binding))
                if binding == "CapsLock"
        ));
    }

    #[test]
    fn cleanup_override_shortcut_mapping_accepts_shift_right_alt_only() {
        assert_eq!(
            cleanup_override_shortcut_from_binding("Shift + RightAlt").unwrap(),
            cleanup_override_shortcut_from_binding("shift-right-option").unwrap()
        );
        assert!(matches!(
            cleanup_override_shortcut_from_binding("F13"),
            Err(settings::SettingsError::InvalidHotkeyBinding(binding)) if binding == "F13"
        ));
    }

    #[test]
    fn selecting_hotkey_mode_updates_snapshot_and_persists_settings() {
        let app_data = tmp();
        let state = RuntimeSnapshot::default();
        let runtime = HotkeyRuntimeHandle::default();

        let snapshot = state
            .set_hotkey_mode(settings::HotkeyModeSetting::Toggle, &app_data, &runtime)
            .unwrap();

        assert_eq!(
            snapshot.settings.hotkey.mode,
            settings::HotkeyModeSetting::Toggle
        );
        assert_eq!(
            settings::SettingsStore::new(&app_data)
                .load()
                .unwrap()
                .hotkey_mode,
            Some(settings::HotkeyModeSetting::Toggle)
        );
        let _ = std::fs::remove_dir_all(app_data);
    }

    #[test]
    fn selecting_cleanup_dial_updates_snapshot_and_persists_settings() {
        let app_data = tmp();
        let state = RuntimeSnapshot::default();
        let runtime = HotkeyRuntimeHandle::default();

        let snapshot = state
            .set_cleanup_dial(CleanupDial::Raw, &app_data, &runtime)
            .unwrap();

        assert_eq!(snapshot.settings.cleanup.default_dial, CleanupDial::Raw);
        assert_eq!(
            settings::SettingsStore::new(&app_data)
                .load()
                .unwrap()
                .cleanup_default_dial,
            Some(CleanupDial::Raw)
        );
        let _ = std::fs::remove_dir_all(app_data);
    }

    #[test]
    fn hotkey_runtime_handle_refuses_binding_change_during_capture() {
        let app_data = tmp();
        let runtime = Arc::new(Mutex::new(HotkeyRuntime::new_wal_only(&app_data).unwrap()));
        let handle = HotkeyRuntimeHandle::default();
        handle.set_runtime(Arc::clone(&runtime));

        runtime
            .lock()
            .unwrap()
            .handle_signal(hotkeys::Signal::Press { at_ms: 0 })
            .unwrap();

        let err = handle.ensure_idle().unwrap_err();

        assert!(matches!(err, HotkeyBindingUpdateError::CaptureActive));
        let _ = runtime
            .lock()
            .unwrap()
            .handle_signal(hotkeys::Signal::Release { at_ms: 400 });
        let _ = runtime
            .lock()
            .unwrap()
            .handle_signal(hotkeys::Signal::Tick { at_ms: 700 });
        let _ = std::fs::remove_dir_all(app_data);
    }

    #[test]
    fn right_alt_role_follows_the_bound_shortcuts() {
        let handle = HotkeyRuntimeHandle::default();
        assert_eq!(handle.right_alt_role(false), None);

        handle.set_primary_shortcut(shortcut_from_binding("RightAlt").unwrap());
        handle.set_cleanup_override_shortcut(Some(
            cleanup_override_shortcut_from_binding("Shift + RightAlt").unwrap(),
        ));
        assert_eq!(
            handle.right_alt_role(false),
            Some(HotkeyShortcutRole::Primary)
        );
        assert_eq!(
            handle.right_alt_role(true),
            Some(HotkeyShortcutRole::CleanupOverride)
        );

        // Rebound away from Right-Alt: a bare press is no longer ours.
        handle.set_primary_shortcut(shortcut_from_binding("F13").unwrap());
        assert_eq!(handle.right_alt_role(false), None);
        assert_eq!(
            handle.right_alt_role(true),
            Some(HotkeyShortcutRole::CleanupOverride)
        );
    }

    #[test]
    fn windows_or_macos_serves_right_alt_natively() {
        let right_alt = shortcut_from_binding("RightAlt").unwrap();
        let shift_right_alt = cleanup_override_shortcut_from_binding("Shift + RightAlt").unwrap();
        let native = cfg!(any(target_os = "windows", target_os = "macos"));
        assert_eq!(served_by_native_listener(&right_alt), native);
        assert_eq!(served_by_native_listener(&shift_right_alt), native);
        for binding in ["F13", "F14", "Control+Space", "Shift+F13"] {
            assert!(!served_by_native_listener(
                &shortcut_from_binding(binding).unwrap()
            ));
        }
    }

    #[cfg(any(target_os = "windows", target_os = "macos"))]
    #[test]
    fn right_alt_registration_reports_the_listener_outcome() {
        let handle = HotkeyRuntimeHandle::default();
        assert!(handle.native_listener_status().is_err()); // not started yet
        *handle.native_listener.lock().unwrap() = Some(Err("no raw input".to_string()));
        assert_eq!(
            handle.native_listener_status(),
            Err("no raw input".to_string())
        );
        *handle.native_listener.lock().unwrap() = Some(Ok(()));
        assert_eq!(handle.native_listener_status(), Ok(()));
    }

    #[test]
    fn recommendation_requires_reviewed_metadata_even_without_downloads() {
        let app_data = tmp();
        let path = write_ready_selectable_asr_registry(&app_data);
        let mut registry: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        registry["models"][0]["sources"] = serde_json::json!([]);
        registry["models"][1]["sha256"] = "TODO".into();
        for reviewed in [true, false] {
            registry["models"][0]["license_review_required"] = (!reviewed).into();
            std::fs::write(&path, serde_json::to_vec(&registry).unwrap()).unwrap();
            let models = models::ModelRegistry::load(&path).unwrap();
            for platform in ["linux", "macos", "windows"] {
                assert_eq!(
                    first_run_asr_recommendation(&models, platform).map(|m| m.id.as_str()),
                    reviewed.then_some("fixture-asr")
                );
            }
        }
        let _ = std::fs::remove_dir_all(app_data);
    }

    #[test]
    fn unreviewed_model_cannot_replace_the_working_selection_or_return_on_restart() {
        let app_data = tmp();
        let registry_path = write_ready_selectable_asr_registry(&app_data);
        let mut registry: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&registry_path).unwrap()).unwrap();
        std::fs::create_dir_all(app_data.join("models")).unwrap();
        std::fs::write(app_data.join("models/fixture-asr.onnx"), b"cpu").unwrap();
        std::fs::write(app_data.join("models/fixture-gpu.bin"), b"gpu").unwrap();
        let store = settings::SettingsStore::new(&app_data);
        let mut saved = store.load().unwrap();
        for (field, value) in [
            ("sha256", serde_json::json!("TODO")),
            ("license_review_required", serde_json::json!(true)),
        ] {
            registry["models"][1]["sha256"] = sha256_for(b"gpu").into();
            registry["models"][1][field] = value;
            std::fs::write(&registry_path, serde_json::to_vec(&registry).unwrap()).unwrap();
            saved.selected_asr_model_id = Some("fixture-asr".into());
            store.save(&saved).unwrap();
            let state = RuntimeSnapshot::default();
            let before = state.refresh_models(&registry_path, &app_data).unwrap();
            assert!(matches!(
                state.select_asr_model("fixture-gpu"),
                Err(SelectModelError::Unavailable(_))
            ));
            assert_eq!(
                state.snapshot().settings.first_run,
                before.settings.first_run
            );
            assert_eq!(
                store.load().unwrap().selected_asr_model_id,
                saved.selected_asr_model_id
            );
            // A previous version allowed the same invalid choice to be saved.
            saved.selected_asr_model_id = Some("fixture-gpu".into());
            store.save(&saved).unwrap();
            let restart = RuntimeSnapshot::default()
                .refresh_models(&registry_path, &app_data)
                .unwrap();
            assert_eq!(
                restart.settings.first_run.selected_asr_model_id.as_deref(),
                Some("fixture-asr")
            );
        }
        std::fs::remove_dir_all(app_data).unwrap();
    }

    #[test]
    fn selecting_unknown_asr_model_is_rejected() {
        let app_data = tmp();
        let registry_path = write_selectable_asr_registry(&app_data);
        let state = RuntimeSnapshot::default();
        state.set_settings_store(&app_data);
        state.refresh_model_readiness(&registry_path, &app_data.join("models"));

        let err = state.select_asr_model("missing-model").unwrap_err();

        assert!(matches!(err, SelectModelError::UnknownModel(model) if model == "missing-model"));
        assert_eq!(
            settings::SettingsStore::new(&app_data)
                .load()
                .unwrap()
                .selected_asr_model_id,
            None
        );
        let _ = std::fs::remove_dir_all(app_data);
    }

    #[test]
    fn selected_asr_runtime_state_blocks_missing_artifact() {
        let app_data = tmp();
        let registry_path =
            write_first_run_registry(&app_data, &sha256_for(b"asr"), &sha256_for(b"vad"));
        let models_dir = app_data.join("models");
        let state = RuntimeSnapshot::default();
        state.refresh_model_readiness(&registry_path, &models_dir);
        let first_run = state.snapshot().settings.first_run;

        let runtime_state = selected_asr_runtime_state(&first_run, &registry_path, &models_dir);

        assert!(matches!(
            runtime_state,
            engine::LocalAsrAdapterState::Blocked {
                selected_model_id: Some(ref model_id),
                lane: engine::EngineLane::LocalCpu,
                ref reason,
            } if model_id == "fixture-asr"
                && reason.contains("selected artifact is missing at")
                && reason.contains("fixture-asr.onnx")
        ));
        let _ = std::fs::remove_dir_all(app_data);
    }

    #[test]
    fn selected_asr_runtime_state_detects_verified_artifact() {
        let app_data = tmp();
        let models_dir = app_data.join("models");
        std::fs::create_dir_all(&models_dir).unwrap();
        let artifact_path = models_dir.join("fixture-asr.onnx");
        std::fs::write(&artifact_path, b"asr").unwrap();
        std::fs::write(models_dir.join("fixture-vad.onnx"), b"vad").unwrap();
        let registry_path =
            write_first_run_registry(&app_data, &sha256_for(b"asr"), &sha256_for(b"vad"));
        let state = RuntimeSnapshot::default();
        state.refresh_model_readiness(&registry_path, &models_dir);
        let first_run = state.snapshot().settings.first_run;

        let runtime_state = selected_asr_runtime_state(&first_run, &registry_path, &models_dir);

        assert_eq!(
            runtime_state,
            engine::LocalAsrAdapterState::VerifiedArtifact {
                spec: engine::LocalAsrAdapterSpec {
                    model_id: "fixture-asr".to_string(),
                    lane: engine::EngineLane::LocalCpu,
                    runtime: "onnxruntime".to_string(),
                    artifact_path,
                    artifact_size_bytes: 3,
                }
            }
        );
        let _ = std::fs::remove_dir_all(app_data);
    }

    #[test]
    fn hotkey_runtime_refuses_asr_adapter_swap_during_capture() {
        let app_data = tmp();
        let mut runtime = HotkeyRuntime::new_wal_only(&app_data).unwrap();
        runtime
            .handle_signal(hotkeys::Signal::Press { at_ms: 0 })
            .unwrap();

        let err = runtime
            .set_asr_adapter_state(engine::LocalAsrAdapterState::Pending {
                selected_model_id: Some("fixture-asr".to_string()),
                lane: engine::EngineLane::LocalCpu,
            })
            .unwrap_err();

        assert!(matches!(err, AsrRuntimeUpdateError::CaptureActive));
        let _ = runtime.handle_signal(hotkeys::Signal::Release { at_ms: 400 });
        let _ = runtime.handle_signal(hotkeys::Signal::Tick { at_ms: 700 });
        let _ = std::fs::remove_dir_all(app_data);
    }

    #[test]
    fn replacement_processor_keeps_lexicon_hints_and_snippets_unless_disabled() {
        struct DictionaryProbe(Arc<Mutex<Option<dictionary::DictionaryPass>>>);
        impl pipeline::CaptureProcessor for DictionaryProbe {
            fn set_cleanup_dial(&mut self, _: CleanupDial) {}

            fn set_dictionary_pass(&mut self, pass: dictionary::DictionaryPass) {
                *self.0.lock().unwrap() = Some(pass);
            }

            fn process_capture(
                &mut self,
                _: &audio::CaptureSessionSummary,
            ) -> Result<Vec<events::SessionEvent>, pipeline::PipelineError> {
                unreachable!("model swaps must not start capture")
            }
        }

        for enabled in [true, false] {
            let root = tmp();
            let store = lexicon::PersonalLexiconStore::new(&root);
            store.upsert("kay dense", "Kaydence", None).unwrap();
            let mut settings = settings::AppSettings::default();
            settings.privacy.personal_lexicon_enabled = enabled;
            let mut runtime =
                HotkeyRuntime::new(&root, &settings, Arc::new(CapsuleStateStore::default()))
                    .unwrap();
            let observed = Arc::new(Mutex::new(None));
            for edited in [false, true] {
                if edited {
                    store.upsert("sig", "Regards", Some("snippet")).unwrap();
                    runtime.update_dictionary_pass(store.to_dictionary_pass().unwrap());
                }
                runtime
                    .replace_asr_processor(Box::new(DictionaryProbe(Arc::clone(&observed))))
                    .unwrap();
                let pass = observed.lock().unwrap().take();
                if enabled {
                    let pass = pass.unwrap();
                    assert!(pass.bias_hints().contains(&"Kaydence".to_string()));
                    assert_eq!(pass.apply_text("kay dense"), "Kaydence");
                    assert_eq!(
                        pass.apply_text("sig"),
                        if edited { "Regards" } else { "sig" }
                    );
                } else {
                    assert!(pass.is_none());
                }
            }
            drop(runtime);
            let _ = std::fs::remove_dir_all(root);
        }
    }

    #[test]
    fn hotkey_runtime_warms_the_capture_processor_before_dictation() {
        let app_data = tmp();
        let calls = Arc::new(Mutex::new(0));
        let mut runtime = HotkeyRuntime::new_wal_only(&app_data)
            .unwrap()
            .with_processor(Box::new(WarmupProcessor {
                calls: Arc::clone(&calls),
            }));

        let lane = runtime.warm_up_asr().unwrap();

        assert_eq!(lane, Some(engine::EngineLane::LocalGpu));
        assert_eq!(*calls.lock().unwrap(), 1);
        let _ = std::fs::remove_dir_all(app_data);
    }

    #[test]
    fn asr_warmup_failure_returns_the_blocked_snapshot_to_setup() {
        let state = RuntimeSnapshot::default();
        let warmup_error = AsrRuntimeUpdateError::Warmup(pipeline::PipelineError::Asr(
            engine::AsrError::Unavailable("Metal initialization failed".to_string()),
        ));

        let snapshot = complete_asr_runtime_update(&state, Err(warmup_error)).unwrap();

        assert_eq!(
            snapshot.settings.first_run.asr_runtime.state,
            settings::FirstRunAsrRuntimeState::Blocked
        );
        assert!(!snapshot.settings.first_run.asr_runtime.adapter_ready);
        assert!(snapshot
            .settings
            .first_run
            .asr_runtime
            .detail
            .contains("Metal initialization failed"));

        let lock_error =
            complete_asr_runtime_update(&state, Err(AsrRuntimeUpdateError::RuntimePoisoned))
                .unwrap_err();
        assert_eq!(lock_error, "ASR runtime lock poisoned");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn quitting_drops_the_processor_even_with_a_retained_hotkey_callback() {
        let calls = Arc::new(Mutex::new(0));
        let runtime = HotkeyRuntime::new_wal_only(tmp())
            .unwrap()
            .with_processor(Box::new(WarmupProcessor {
                calls: calls.clone(),
            }));
        let callback = Arc::new(Mutex::new(runtime));
        let handle = HotkeyRuntimeHandle::default();
        handle.set_runtime(callback.clone());
        assert_eq!(Arc::strong_count(&calls), 2);
        handle.release_asr_on_exit();
        handle.release_asr_on_exit();
        assert_eq!(Arc::strong_count(&calls), 1);
        assert_eq!(Arc::strong_count(&callback), 1);
    }

    #[test]
    fn destructive_history_actions_require_exclusive_idle_capture() {
        let app_data = tmp();
        let runtime = Arc::new(Mutex::new(HotkeyRuntime::new_wal_only(&app_data).unwrap()));
        let handle = HotkeyRuntimeHandle::default();
        handle.set_runtime(runtime.clone());
        handle
            .while_capture_idle(|| {
                assert!(runtime.try_lock().is_err());
                Ok(())
            })
            .unwrap();
        let mut guard = runtime.lock().unwrap();
        assert!(handle.while_capture_idle::<()>(|| panic!("busy")).is_err());
        guard
            .handle_signal(hotkeys::Signal::Press { at_ms: 0 })
            .unwrap();
        drop(guard);
        assert!(handle
            .while_capture_idle::<()>(|| panic!("recording"))
            .is_err());
        runtime
            .lock()
            .unwrap()
            .handle_signal(hotkeys::Signal::Release { at_ms: 200 })
            .unwrap();
        assert!(handle.while_capture_idle(|| Ok(())).is_ok());
    }

    #[test]
    fn hotkey_runtime_switches_to_toggle_mode_when_idle() {
        let app_data = tmp();
        let mut runtime = HotkeyRuntime::new_wal_only(&app_data).unwrap();

        runtime
            .set_hotkey_mode(
                settings::HotkeyModeSetting::Toggle,
                settings::CaptureSettings::default(),
            )
            .unwrap();

        assert_eq!(
            runtime
                .handle_signal(hotkeys::Signal::Press { at_ms: 0 })
                .unwrap(),
            None
        );
        assert!(matches!(
            runtime.coordinator.state(),
            hotkeys::CaptureState::Capturing { .. }
        ));
        assert_eq!(
            runtime
                .handle_signal(hotkeys::Signal::Release { at_ms: 200 })
                .unwrap(),
            None
        );
        assert!(matches!(
            runtime.coordinator.state(),
            hotkeys::CaptureState::Capturing { .. }
        ));
        assert_eq!(
            runtime
                .handle_signal(hotkeys::Signal::Press { at_ms: 500 })
                .unwrap(),
            Some(800)
        );
        assert!(matches!(
            runtime.coordinator.state(),
            hotkeys::CaptureState::Finalizing { ends_ms: 800, .. }
        ));
        let _ = std::fs::remove_dir_all(app_data);
    }

    #[test]
    fn hotkey_runtime_refuses_mode_change_during_capture() {
        let app_data = tmp();
        let mut runtime = HotkeyRuntime::new_wal_only(&app_data).unwrap();

        runtime
            .handle_signal(hotkeys::Signal::Press { at_ms: 0 })
            .unwrap();
        let err = runtime
            .set_hotkey_mode(
                settings::HotkeyModeSetting::Toggle,
                settings::CaptureSettings::default(),
            )
            .unwrap_err();

        assert!(matches!(err, HotkeyModeUpdateError::CaptureActive));
        let _ = runtime.handle_signal(hotkeys::Signal::Release { at_ms: 400 });
        let _ = runtime.handle_signal(hotkeys::Signal::Tick { at_ms: 700 });
        let _ = std::fs::remove_dir_all(app_data);
    }

    #[test]
    fn app_cleanup_is_exact_persisted_and_removable_without_changing_defaults() {
        let root = tmp();
        let store = settings::SettingsStore::new(&root);
        let initial = settings::UserSettingsFile {
            hotkey_primary_binding: Some("F13".into()),
            cleanup_default_dial: Some(CleanupDial::Light),
            ..Default::default()
        };
        store.save(&initial).unwrap();
        let app = detected_app();
        store
            .set_app_cleanup_rule(app.clone(), Some(CleanupDial::Raw))
            .unwrap();
        let loaded = settings::SettingsStore::new(&root).load().unwrap();
        let profiles = cleanup_profiles(&loaded.app_cleanup_rules);
        assert_eq!(profiles.resolve(&app).cleanup_dial, CleanupDial::Raw);
        let same_name = events::AppRef {
            id: "other.editor".into(),
            name: app.name.clone(),
        };
        assert!(!profiles.resolve(&same_name).user_edited);
        assert!(store
            .set_app_cleanup_rule(app.clone(), Some(CleanupDial::Full))
            .is_err());
        assert!(store
            .set_app_cleanup_rule(profiles::unknown_app_ref(), Some(CleanupDial::Light))
            .is_err());
        assert_eq!(store.load().unwrap(), loaded);
        let rules = store
            .set_app_cleanup_rule(app.clone(), Some(CleanupDial::Light))
            .unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].dial, CleanupDial::Light);
        store.set_app_cleanup_rule(app, None).unwrap();
        assert_eq!(store.load().unwrap(), initial);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn changing_app_cleanup_during_capture_applies_only_to_the_next_utterance() {
        let root = tmp();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let resolver = |dial| {
            Box::new(profiles::SessionTargetResolver::new(
                profiles::StaticFrontmostAppDetector::new(detected_app()),
                cleanup_profiles(&[settings::AppCleanupRule {
                    app: detected_app(),
                    dial,
                }]),
            ))
        };
        let mut runtime = HotkeyRuntime::new_wal_only(&root)
            .unwrap()
            .with_target_resolver(resolver(CleanupDial::Raw))
            .with_processor(Box::new(ScriptedProcessor::new(Arc::clone(&seen))))
            .with_injector(Box::new(TestInjector::no_target()));
        for at_ms in [0, 1000] {
            runtime
                .handle_signal(hotkeys::Signal::Press { at_ms })
                .unwrap();
            runtime.target_resolver = resolver(CleanupDial::Light);
            runtime
                .handle_signal(hotkeys::Signal::Release { at_ms: at_ms + 400 })
                .unwrap();
            runtime
                .handle_signal(hotkeys::Signal::Tick { at_ms: at_ms + 700 })
                .unwrap();
        }
        assert_eq!(
            *seen.lock().unwrap(),
            vec![CleanupDial::Raw, CleanupDial::Light]
        );
        drop(runtime);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn hotkey_runtime_uses_cleanup_default_for_default_profile() {
        let app_data = tmp();
        let delivered = Arc::new(Mutex::new(Vec::new()));
        let seen_dials = Arc::new(Mutex::new(Vec::new()));
        let mut runtime = HotkeyRuntime::new_wal_only(&app_data)
            .unwrap()
            .with_target_resolver(Box::new(profiles::SessionTargetResolver::new(
                profiles::StaticFrontmostAppDetector::new(detected_app()),
                profiles::ProfileStore::default(),
            )))
            .with_processor(Box::new(ScriptedProcessor::new(Arc::clone(&seen_dials))))
            .with_injector(Box::new(TestInjector::native(Arc::clone(&delivered))));
        runtime.set_default_cleanup_dial(CleanupDial::Full).unwrap();

        runtime
            .handle_signal(hotkeys::Signal::Press { at_ms: 0 })
            .unwrap();
        let id = runtime.recorder.active_session_id().unwrap();
        runtime
            .handle_signal(hotkeys::Signal::Release { at_ms: 400 })
            .unwrap();
        runtime
            .handle_signal(hotkeys::Signal::Tick { at_ms: 700 })
            .unwrap();

        assert_eq!(*seen_dials.lock().unwrap(), vec![CleanupDial::Full]);
        let session = runtime.history.get_session(id).unwrap().unwrap();
        assert_eq!(session.clean_text.as_deref(), Some("Hello captain."));
        assert_eq!(session.cleanup_dial, Some(CleanupDial::Full));
        assert_eq!(*delivered.lock().unwrap(), vec!["Hello captain."]);
        let _ = std::fs::remove_dir_all(app_data);
    }

    #[test]
    fn hotkey_runtime_keeps_user_edited_profile_cleanup_over_default() {
        let app_data = tmp();
        let delivered = Arc::new(Mutex::new(Vec::new()));
        let seen_dials = Arc::new(Mutex::new(Vec::new()));
        let mut runtime = HotkeyRuntime::new_wal_only(&app_data)
            .unwrap()
            .with_target_resolver(Box::new(profiles::SessionTargetResolver::new(
                profiles::StaticFrontmostAppDetector::new(detected_app()),
                matching_profiles(CleanupDial::Full),
            )))
            .with_processor(Box::new(ScriptedProcessor::new(Arc::clone(&seen_dials))))
            .with_injector(Box::new(TestInjector::native(Arc::clone(&delivered))));
        runtime.set_default_cleanup_dial(CleanupDial::Raw).unwrap();

        runtime
            .handle_signal(hotkeys::Signal::Press { at_ms: 0 })
            .unwrap();
        let id = runtime.recorder.active_session_id().unwrap();
        runtime
            .handle_signal(hotkeys::Signal::Release { at_ms: 400 })
            .unwrap();
        runtime
            .handle_signal(hotkeys::Signal::Tick { at_ms: 700 })
            .unwrap();

        assert_eq!(*seen_dials.lock().unwrap(), vec![CleanupDial::Full]);
        let session = runtime.history.get_session(id).unwrap().unwrap();
        assert_eq!(session.cleanup_dial, Some(CleanupDial::Full));
        assert_eq!(*delivered.lock().unwrap(), vec!["Hello captain."]);
        let _ = std::fs::remove_dir_all(app_data);
    }

    #[test]
    fn hotkey_runtime_refuses_cleanup_default_change_during_capture() {
        let app_data = tmp();
        let mut runtime = HotkeyRuntime::new_wal_only(&app_data).unwrap();

        runtime
            .handle_signal(hotkeys::Signal::Press { at_ms: 0 })
            .unwrap();
        let err = runtime
            .set_default_cleanup_dial(CleanupDial::Raw)
            .unwrap_err();

        assert!(matches!(err, CleanupDialUpdateError::CaptureActive));
        let _ = runtime.handle_signal(hotkeys::Signal::Release { at_ms: 400 });
        let _ = runtime.handle_signal(hotkeys::Signal::Tick { at_ms: 700 });
        let _ = std::fs::remove_dir_all(app_data);
    }

    #[test]
    fn writable_sessions_folder_protects_audio_when_parent_marker_fails() {
        let root = tmp();
        let sessions = root.join("sessions");
        let id = events::SessionId::new(ulid::Ulid::new());
        let mut store = history::HistoryStore::open(&root).unwrap();
        let wav = audio::wal::WalWriter::create(&sessions, &id.0.to_string())
            .unwrap()
            .finalize()
            .unwrap();
        let [blocked, fallback] = audio_exclusions(&sessions, id);
        std::fs::create_dir(&blocked).unwrap();
        assert!(exclude_from_recovery(&sessions, id));
        assert!(fallback.is_file());
        std::fs::remove_dir(blocked).unwrap();
        std::fs::File::options()
            .write(true)
            .open(&fallback)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000))
            .unwrap();
        store.sweep_retention(30, &root).unwrap();
        assert!(wav.exists() && fallback.exists());
        drop(store);
        let mut store = history::HistoryStore::open(&root).unwrap();
        assert_eq!(
            recover_history_audio_with(&mut store, &root, |_| false).unwrap(),
            0
        );
        assert!(wav.exists() && fallback.exists());
        assert!(store.get_session(id).unwrap().is_none());
        assert_eq!(recover_history_audio(&mut store, &root).unwrap(), 0);
        assert!(!wav.exists() && !fallback.exists());
        drop(store);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn protected_capture_never_imports_after_both_marker_writes_fail() {
        for restart in [false, true] {
            let root = tmp();
            let mut rt = HotkeyRuntime::new_wal_only(&root)
                .unwrap()
                .with_target_resolver(Box::new(QueueTargetResolver::new(vec![session_target(
                    detected_app(),
                    CleanupDial::Light,
                )])))
                .with_processor(Box::new(ScriptedProcessor::new(Default::default())))
                .with_injector(Box::new(TestInjector::native(Default::default())));
            rt.capsule_state.preview.set_enabled(true);
            rt.handle_signal(hotkeys::Signal::Press { at_ms: 0 })
                .unwrap();
            let id = rt.recorder.active_session_id().unwrap();
            let sessions = root.join("sessions");
            let wav = sessions.join(format!("{}.wav", id.0));
            for block in audio_exclusions(&sessions, id) {
                std::fs::create_dir(block).unwrap();
            }
            let mut secure = TestInjector::no_target();
            secure.field = inject::FieldKind::Secure;
            rt.capsule_state.preview.run_pending_until_refusal(
                &mut QueueTargetResolver::new(vec![session_target(
                    detected_app(),
                    CleanupDial::Light,
                )]),
                &secure,
            );
            assert!(!wav.exists() && wav.with_extension("erase").is_file());
            for block in audio_exclusions(&sessions, id) {
                std::fs::remove_dir(block).unwrap();
            }
            if !restart {
                rt.handle_signal(hotkeys::Signal::Release { at_ms: 400 })
                    .unwrap();
                rt.handle_signal(hotkeys::Signal::Tick { at_ms: 700 })
                    .unwrap();
                assert_eq!(
                    rt.capsule_state.snapshot(current_unix_ms()).state,
                    "refused"
                );
                assert!(!wav.with_extension("erase").exists());
            }
            drop(rt);
            let mut store = history::HistoryStore::open(&root).unwrap();
            assert_eq!(recover_history_audio(&mut store, &root).unwrap(), 0);
            assert!(!wav.exists() && !wav.with_extension("erase").exists());
            assert!(store.get_session(id).unwrap().is_none());
            drop(store);
            std::fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn secure_release_before_focus_returns_cannot_leave_a_recoverable_wav() {
        let root = tmp();
        let mut rt = HotkeyRuntime::new_wal_only(&root)
            .unwrap()
            .with_target_resolver(Box::new(QueueTargetResolver::new(vec![session_target(
                detected_app(),
                CleanupDial::Light,
            )])))
            .with_processor(Box::new(ScriptedProcessor::new(Default::default())))
            .with_injector(Box::new(TestInjector::native(Default::default())));
        rt.handle_signal(hotkeys::Signal::Press { at_ms: 0 })
            .unwrap();
        let id = rt.recorder.active_session_id().unwrap();
        let mut secure = TestInjector::no_target();
        secure.field = inject::FieldKind::Secure;
        rt.injector = Box::new(secure);
        rt.handle_signal(hotkeys::Signal::Release { at_ms: 400 })
            .unwrap();
        assert!(audio_cleanup_marker(rt.recorder.sessions_dir(), id).is_file());
        let delivered = Arc::new(Mutex::new(Vec::new()));
        rt.injector = Box::new(TestInjector::native(delivered.clone()));
        rt.handle_signal(hotkeys::Signal::Tick { at_ms: 700 })
            .unwrap();
        assert!(rt.history.get_session(id).unwrap().is_none());
        assert!(delivered.lock().unwrap().is_empty());
        assert_eq!(
            rt.capsule_state.snapshot(current_unix_ms()).state,
            "refused"
        );
        drop(rt);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn generic_purge_leaves_exclusion_until_audio_cleanup_checks_the_wav() {
        let root = tmp();
        let sessions = root.join("sessions");
        let id = events::SessionId::new(ulid::Ulid::new());
        let mut store = history::HistoryStore::open(&root).unwrap();
        let wav = audio::wal::WalWriter::create(&sessions, &id.0.to_string())
            .unwrap()
            .finalize()
            .unwrap();
        let fallback = audio_exclusions(&sessions, id)[1].clone();
        privacy_fs::write_private_file(&fallback, b"").unwrap();
        store.purge_all(&root).unwrap();
        assert!(!wav.exists() && fallback.is_file());
        assert_eq!(recover_history_audio(&mut store, &root).unwrap(), 0);
        assert!(!fallback.exists());
        drop(store);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn failed_secure_cleanup_stays_excluded_until_restart_can_erase_the_audio() {
        let root = tmp();
        let sessions = root.join("sessions");
        let id = events::SessionId::new(ulid::Ulid::new());
        let mut writer = audio::wal::WalWriter::create(&sessions, &id.0.to_string()).unwrap();
        writer.append(&[0.1; 320]).unwrap();
        let wav = writer.finalize().unwrap();
        let marker = audio_cleanup_marker(&sessions, id);
        assert!(!retire_recording(&sessions, id, |_| false));
        assert!(std::fs::read(&marker).unwrap().is_empty());
        {
            let mut store = history::HistoryStore::open(&root).unwrap();
            assert_eq!(
                recover_history_audio_with(&mut store, &root, |_| false).unwrap(),
                0
            );
            assert!(store.get_session(id).unwrap().is_none());
            assert!(marker.exists() && wav.exists());
        }
        let mut store = history::HistoryStore::open(&root).unwrap();
        assert_eq!(recover_history_audio(&mut store, &root).unwrap(), 0);
        assert!(!marker.exists() && !wav.exists());
        assert!(store.get_session(id).unwrap().is_none());
        drop(store);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn recover_history_audio_surfaces_untracked_wal_once() {
        let app_data = tmp();
        let id = events::SessionId::new(ulid::Ulid::new());
        let sessions_dir = app_data.join("sessions");
        let mut writer = audio::wal::WalWriter::create(&sessions_dir, &id.0.to_string()).unwrap();
        writer.append(&vec![0.1f32; 240]).unwrap();
        let wal_path = writer.path().to_path_buf();
        drop(writer);
        let mut store = history::HistoryStore::open(&app_data).unwrap();

        assert_eq!(recover_history_audio(&mut store, &app_data).unwrap(), 1);
        assert_eq!(recover_history_audio(&mut store, &app_data).unwrap(), 0);

        let session = store.get_session(id).unwrap().unwrap();
        assert_eq!(
            session.audio_path.as_deref(),
            Some(wal_path.to_str().unwrap())
        );
        assert_eq!(
            session.failure.as_ref().map(|failure| failure.stage),
            Some(events::Stage::Capture)
        );
        assert!(session
            .failure
            .as_ref()
            .unwrap()
            .error
            .contains("240 samples preserved"));
        assert_eq!(session.event_count, 2);
        let _ = std::fs::remove_dir_all(app_data);
    }

    #[test]
    fn hotkey_runtime_processes_finalized_capture_and_holds_when_no_target() {
        let app_data = tmp();
        let seen_dials = Arc::new(Mutex::new(Vec::new()));
        let mut runtime = HotkeyRuntime::new_wal_only(&app_data)
            .unwrap()
            .with_target_resolver(Box::new(profiles::SessionTargetResolver::new(
                profiles::StaticFrontmostAppDetector::new(detected_app()),
                matching_profiles(CleanupDial::Full),
            )))
            .with_processor(Box::new(ScriptedProcessor::new(Arc::clone(&seen_dials))))
            .with_injector(Box::new(TestInjector::no_target()));

        assert_eq!(
            runtime
                .handle_signal(hotkeys::Signal::Press { at_ms: 0 })
                .unwrap(),
            None
        );
        let id = runtime.recorder.active_session_id().unwrap();
        assert_eq!(
            runtime
                .handle_signal(hotkeys::Signal::Release { at_ms: 400 })
                .unwrap(),
            Some(700)
        );
        assert_eq!(
            runtime
                .handle_signal(hotkeys::Signal::Tick { at_ms: 700 })
                .unwrap(),
            None
        );

        let path = app_data.join("sessions").join(format!("{}.wav", id.0));
        assert!(runtime.recorder.active_session_id().is_none());
        assert!(path.exists());
        assert_eq!(&std::fs::read(&path).unwrap()[0..4], b"RIFF");
        assert!(app_data.join(history::HISTORY_DB_FILE).exists());

        let session = runtime.history.get_session(id).unwrap().unwrap();
        assert_eq!(session.target_app, Some(detected_app()));
        assert_eq!(session.audio_path.as_deref(), Some(path.to_str().unwrap()));
        assert_eq!(session.raw_text.as_deref(), Some("um hello captain"));
        assert_eq!(session.clean_text.as_deref(), Some("Hello captain."));
        assert_eq!(session.cleanup_dial, Some(CleanupDial::Full));
        assert_eq!(session.held_reason, Some(HoldReason::NoTarget));
        assert_eq!(session.event_count, 5);
        assert_eq!(*seen_dials.lock().unwrap(), vec![CleanupDial::Full]);
        assert_eq!(
            runtime.history.events_for_session(id).unwrap(),
            vec![
                events::SessionEvent::Started {
                    id,
                    target_app: detected_app(),
                    at_ms: 0,
                },
                audio::CaptureSessionSummary {
                    id,
                    wal_path: path,
                    samples_written: 0,
                    dropped_input_samples: 0,
                    started_ms: 0,
                    finalized_ms: 700
                }
                .audio_persisted_event(),
                events::SessionEvent::RawFinal {
                    id,
                    text: "um hello captain".to_string(),
                },
                events::SessionEvent::CleanFinal {
                    id,
                    text: "Hello captain.".to_string(),
                    dial: CleanupDial::Full,
                },
                events::SessionEvent::Held {
                    id,
                    reason: HoldReason::NoTarget,
                },
            ]
        );
        let _ = std::fs::remove_dir_all(app_data);
    }

    #[test]
    fn hotkey_runtime_injects_committed_text_when_backend_succeeds() {
        let app_data = tmp();
        let delivered = Arc::new(Mutex::new(Vec::new()));
        let seen_dials = Arc::new(Mutex::new(Vec::new()));
        let mut runtime = HotkeyRuntime::new_wal_only(&app_data)
            .unwrap()
            .with_target_resolver(Box::new(profiles::SessionTargetResolver::new(
                profiles::StaticFrontmostAppDetector::new(detected_app()),
                matching_profiles(CleanupDial::Light),
            )))
            .with_processor(Box::new(ScriptedProcessor::new(Arc::clone(&seen_dials))))
            .with_injector(Box::new(TestInjector::native(Arc::clone(&delivered))));

        runtime
            .handle_signal(hotkeys::Signal::Press { at_ms: 0 })
            .unwrap();
        let id = runtime.recorder.active_session_id().unwrap();
        runtime
            .handle_signal(hotkeys::Signal::Release { at_ms: 400 })
            .unwrap();
        runtime
            .handle_signal(hotkeys::Signal::Tick { at_ms: 700 })
            .unwrap();

        assert_eq!(*delivered.lock().unwrap(), vec!["Hello captain."]);
        let session = runtime.history.get_session(id).unwrap().unwrap();
        assert_eq!(session.injected_method, Some(InjectMethod::Native));
        assert_eq!(
            runtime.history.events_for_session(id).unwrap().last(),
            Some(&events::SessionEvent::Injected {
                id,
                method: InjectMethod::Native,
            })
        );
        assert!(runtime.take_first_dictation_completion());
        assert!(!runtime.take_first_dictation_completion());
        let _ = std::fs::remove_dir_all(app_data);
    }

    #[test]
    fn hotkey_runtime_cleanup_override_uses_raw_for_one_capture() {
        let app_data = tmp();
        let delivered = Arc::new(Mutex::new(Vec::new()));
        let seen_dials = Arc::new(Mutex::new(Vec::new()));
        let mut runtime = HotkeyRuntime::new_wal_only(&app_data)
            .unwrap()
            .with_target_resolver(Box::new(profiles::SessionTargetResolver::new(
                profiles::StaticFrontmostAppDetector::new(detected_app()),
                matching_profiles(CleanupDial::Light),
            )))
            .with_processor(Box::new(ScriptedProcessor::new(Arc::clone(&seen_dials))))
            .with_injector(Box::new(TestInjector::native(Arc::clone(&delivered))));

        runtime
            .handle_shortcut_signal(
                HotkeyShortcutRole::CleanupOverride,
                hotkeys::Signal::Press { at_ms: 0 },
            )
            .unwrap();
        let raw_id = runtime.recorder.active_session_id().unwrap();
        assert_eq!(
            runtime
                .handle_signal(hotkeys::Signal::Release { at_ms: 400 })
                .unwrap(),
            None
        );
        assert!(matches!(
            runtime.coordinator.state(),
            hotkeys::CaptureState::Capturing { .. }
        ));
        assert_eq!(
            runtime
                .handle_shortcut_signal(
                    HotkeyShortcutRole::CleanupOverride,
                    hotkeys::Signal::Release { at_ms: 500 },
                )
                .unwrap(),
            Some(800)
        );
        runtime
            .handle_signal(hotkeys::Signal::Tick { at_ms: 800 })
            .unwrap();

        runtime
            .handle_signal(hotkeys::Signal::Press { at_ms: 1_000 })
            .unwrap();
        let light_id = runtime.recorder.active_session_id().unwrap();
        runtime
            .handle_signal(hotkeys::Signal::Release { at_ms: 1_400 })
            .unwrap();
        runtime
            .handle_signal(hotkeys::Signal::Tick { at_ms: 1_700 })
            .unwrap();

        assert_eq!(
            *delivered.lock().unwrap(),
            vec!["um hello captain", "Hello captain."]
        );
        assert_eq!(
            *seen_dials.lock().unwrap(),
            vec![CleanupDial::Raw, CleanupDial::Light]
        );

        let raw_session = runtime.history.get_session(raw_id).unwrap().unwrap();
        assert_eq!(raw_session.raw_text.as_deref(), Some("um hello captain"));
        assert_eq!(raw_session.clean_text, None);
        assert_eq!(raw_session.cleanup_dial, None);
        assert_eq!(raw_session.injected_method, Some(InjectMethod::Native));

        let light_session = runtime.history.get_session(light_id).unwrap().unwrap();
        assert_eq!(light_session.raw_text.as_deref(), Some("um hello captain"));
        assert_eq!(light_session.clean_text.as_deref(), Some("Hello captain."));
        assert_eq!(light_session.cleanup_dial, Some(CleanupDial::Light));
        assert_eq!(light_session.injected_method, Some(InjectMethod::Native));
        let _ = std::fs::remove_dir_all(app_data);
    }

    #[test]
    fn hotkey_runtime_first_run_proof_keeps_zero_sample_microphone_pending() {
        let app_data = tmp();
        let delivered = Arc::new(Mutex::new(Vec::new()));
        let seen_dials = Arc::new(Mutex::new(Vec::new()));
        let mut runtime = HotkeyRuntime::new_wal_only(&app_data)
            .unwrap()
            .with_target_resolver(Box::new(profiles::SessionTargetResolver::new(
                profiles::StaticFrontmostAppDetector::new(detected_app()),
                matching_profiles(CleanupDial::Light),
            )))
            .with_processor(Box::new(ScriptedProcessor::new(Arc::clone(&seen_dials))))
            .with_injector(Box::new(TestInjector::native(Arc::clone(&delivered))));

        runtime
            .handle_signal(hotkeys::Signal::Press { at_ms: 0 })
            .unwrap();
        runtime
            .handle_signal(hotkeys::Signal::Release { at_ms: 400 })
            .unwrap();
        runtime
            .handle_signal(hotkeys::Signal::Tick { at_ms: 700 })
            .unwrap();

        let proof = runtime.take_first_run_proof();

        assert!(proof.first_dictation_completed);
        assert!(!proof.microphone_permission_ready);
        let _ = std::fs::remove_dir_all(app_data);
    }

    #[test]
    fn hotkey_runtime_holds_when_focus_changes_before_delivery() {
        let app_data = tmp();
        let delivered = Arc::new(Mutex::new(Vec::new()));
        let seen_dials = Arc::new(Mutex::new(Vec::new()));
        let mut runtime = HotkeyRuntime::new_wal_only(&app_data)
            .unwrap()
            .with_target_resolver(Box::new(QueueTargetResolver::new(vec![
                session_target(detected_app(), CleanupDial::Light),
                session_target(other_app(), CleanupDial::Light),
            ])))
            .with_processor(Box::new(ScriptedProcessor::new(Arc::clone(&seen_dials))))
            .with_injector(Box::new(TestInjector::native(Arc::clone(&delivered))));

        runtime
            .handle_signal(hotkeys::Signal::Press { at_ms: 0 })
            .unwrap();
        let id = runtime.recorder.active_session_id().unwrap();
        runtime
            .handle_signal(hotkeys::Signal::Release { at_ms: 400 })
            .unwrap();
        runtime
            .handle_signal(hotkeys::Signal::Tick { at_ms: 700 })
            .unwrap();

        assert!(delivered.lock().unwrap().is_empty());
        let session = runtime.history.get_session(id).unwrap().unwrap();
        assert_eq!(session.held_reason, Some(HoldReason::FocusChanged));
        assert_eq!(session.injected_method, None);
        assert_eq!(
            runtime.history.events_for_session(id).unwrap().last(),
            Some(&events::SessionEvent::Held {
                id,
                reason: HoldReason::FocusChanged,
            })
        );
        assert!(!runtime.take_first_dictation_completion());
        let _ = std::fs::remove_dir_all(app_data);
    }

    #[test]
    fn same_app_window_change_at_preview_release_or_delivery_holds_until_explicit_retry() {
        for stage in ["preview", "other_app", "release", "delivery"] {
            let root = tmp();
            let delivered = Arc::new(Mutex::new(Vec::new()));
            let mut rt = HotkeyRuntime::new_wal_only(&root)
                .unwrap()
                .with_target_resolver(Box::new(QueueTargetResolver::new(vec![session_target(
                    detected_app(),
                    CleanupDial::Light,
                )])))
                .with_processor(Box::new(ScriptedProcessor::new(Default::default())))
                .with_injector(Box::new(TestInjector::native(delivered.clone())));
            rt.capsule_state
                .preview
                .set_enabled(matches!(stage, "preview" | "other_app"));
            rt.handle_signal(hotkeys::Signal::Press { at_ms: 0 })
                .unwrap();
            let id = rt.recorder.active_session_id().unwrap();
            let pin = rt.capture_window.original.clone();
            if matches!(stage, "preview" | "other_app") {
                // The second case sees app B but the original window is
                // already current again when the later field query finishes.
                pin.set_current(stage == "other_app");
                rt.capsule_state.preview.run_pending_until_refusal(
                    &mut QueueTargetResolver::new(vec![session_target(
                        if stage == "other_app" {
                            other_app()
                        } else {
                            detected_app()
                        },
                        CleanupDial::Light,
                    )]),
                    &TestInjector::native(delivered.clone()),
                );
            }
            pin.set_current(stage != "release");
            rt.handle_signal(hotkeys::Signal::Release { at_ms: 400 })
                .unwrap();
            pin.set_current(stage != "delivery");
            rt.handle_signal(hotkeys::Signal::Tick { at_ms: 700 })
                .unwrap();
            let session = rt.history.get_session(id).unwrap().unwrap();
            assert_eq!(
                session.held_reason,
                Some(HoldReason::FocusChanged),
                "{stage}"
            );
            assert!(delivered.lock().unwrap().is_empty());
            let key = id.0.to_string();
            let original = rt.capsule_state.retry_window(&key).unwrap();
            assert!(CapsuleStateStore::default().retry_window(&key).is_none());
            let text = session.clean_text.or(session.raw_text).unwrap();
            pin.set_current(false);
            assert!(retry_held_insert(
                &mut rt.history,
                id,
                &text,
                rt.injector.as_mut(),
                false,
                || original.matches_current()
            )
            .is_err());
            assert!(delivered.lock().unwrap().is_empty());
            pin.set_current(true);
            retry_held_insert(
                &mut rt.history,
                id,
                &text,
                rt.injector.as_mut(),
                false,
                || original.matches_current(),
            )
            .unwrap();
            assert_eq!(&*delivered.lock().unwrap(), &[text]);
            drop(rt);
            let _ = std::fs::remove_dir_all(root);
        }
    }

    #[test]
    fn unverified_fields_warn_per_app_or_refuse_under_strict_policy() {
        for policy in [
            inject::UnknownFieldPolicy::Lenient,
            inject::UnknownFieldPolicy::Strict,
        ] {
            let root = tmp();
            let delivered = Arc::new(Mutex::new(Vec::new()));
            let mut injector = TestInjector::native(delivered.clone());
            injector.field = inject::FieldKind::Unknown;
            let mut rt = HotkeyRuntime::new_wal_only(&root)
                .unwrap()
                .with_target_resolver(Box::new(QueueTargetResolver::new(vec![session_target(
                    detected_app(),
                    CleanupDial::Light,
                )])))
                .with_processor(Box::new(ScriptedProcessor::new(Default::default())))
                .with_injector(Box::new(injector));
            rt.unknown_field_policy = policy;
            rt.handle_signal(hotkeys::Signal::Press { at_ms: 0 })
                .unwrap();
            let id = rt.recorder.active_session_id().unwrap();
            rt.handle_signal(hotkeys::Signal::Release { at_ms: 400 })
                .unwrap();
            rt.handle_signal(hotkeys::Signal::Tick { at_ms: 700 })
                .unwrap();
            let snap = rt.capsule_state.snapshot(current_unix_ms());
            if policy == inject::UnknownFieldPolicy::Lenient {
                assert_eq!(snap.state, "delivered");
                let reason = snap.reason.unwrap();
                assert!(
                    reason.contains("Field unverified") && reason.contains(&detected_app().name)
                );
                assert_eq!(delivered.lock().unwrap().len(), 1);
            } else {
                assert_eq!(snap.state, "refused");
                assert!(rt.history.get_session(id).unwrap().is_none());
                assert!(delivered.lock().unwrap().is_empty());
            }
            drop(rt);
            std::fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn focus_policy_persists_only_when_the_capture_owner_can_apply_it() {
        use settings::UnknownFocusPolicy::{Refuse, WarnAndAllow};
        let root = tmp();
        let state = RuntimeSnapshot::default();
        let rt = Arc::new(Mutex::new(HotkeyRuntime::new_wal_only(&root).unwrap()));
        let owner = HotkeyRuntimeHandle::default();
        owner.set_runtime(rt.clone());
        assert!(owner.update_focus_policy(&state, Refuse).is_err());
        state.set_settings_store(&root);
        assert_eq!(
            owner
                .update_focus_policy(&state, Refuse)
                .unwrap()
                .settings
                .injection
                .unknown_focus_policy,
            Refuse
        );
        let mut active = rt.lock().unwrap();
        assert_eq!(
            active.unknown_field_policy,
            inject::UnknownFieldPolicy::Strict
        );
        assert!(owner.update_focus_policy(&state, WarnAndAllow).is_err());
        active
            .handle_signal(hotkeys::Signal::Press { at_ms: 0 })
            .unwrap();
        drop(active);
        assert!(owner.update_focus_policy(&state, WarnAndAllow).is_err());
        assert_eq!(
            state
                .settings_store()
                .unwrap()
                .load()
                .unwrap()
                .unknown_focus_policy,
            Some(Refuse)
        );
        rt.lock()
            .unwrap()
            .handle_signal(hotkeys::Signal::Release { at_ms: 100 })
            .unwrap();
        owner.update_focus_policy(&state, WarnAndAllow).unwrap();
        assert_eq!(
            rt.lock().unwrap().unknown_field_policy,
            inject::UnknownFieldPolicy::Lenient
        );
        drop((owner, rt));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn stale_missing_and_evicted_windows_are_copy_only() {
        let store = CapsuleStateStore::default();
        assert!(!inject::WindowBinding::default().matches_current());
        store.remember_window("unknown", &inject::WindowBinding::default());
        assert!(store.retry_window("unknown").is_none());
        for i in 0..33 {
            store.remember_window(&i.to_string(), &inject::WindowBinding::test_window());
        }
        assert!(store.retry_window("0").is_none());
        assert!(store.retry_window("1").is_some());
        store.forget_window("1");
        assert!(store.retry_window("1").is_none());
    }

    #[test]
    fn hotkey_runtime_holds_when_target_identity_is_unknown() {
        let app_data = tmp();
        let delivered = Arc::new(Mutex::new(Vec::new()));
        let seen_dials = Arc::new(Mutex::new(Vec::new()));
        let mut runtime = HotkeyRuntime::new_wal_only(&app_data)
            .unwrap()
            .with_target_resolver(Box::new(profiles::SessionTargetResolver::new(
                profiles::StaticFrontmostAppDetector::unknown(),
                profiles::ProfileStore::default(),
            )))
            .with_processor(Box::new(ScriptedProcessor::new(Arc::clone(&seen_dials))))
            .with_injector(Box::new(TestInjector::native(Arc::clone(&delivered))));

        runtime
            .handle_signal(hotkeys::Signal::Press { at_ms: 0 })
            .unwrap();
        let id = runtime.recorder.active_session_id().unwrap();
        runtime
            .handle_signal(hotkeys::Signal::Release { at_ms: 400 })
            .unwrap();
        runtime
            .handle_signal(hotkeys::Signal::Tick { at_ms: 700 })
            .unwrap();

        assert!(delivered.lock().unwrap().is_empty());
        let session = runtime.history.get_session(id).unwrap().unwrap();
        assert_eq!(session.target_app, Some(profiles::unknown_app_ref()));
        assert_eq!(session.held_reason, Some(HoldReason::FocusChanged));
        assert_eq!(session.injected_method, None);
        let _ = std::fs::remove_dir_all(app_data);
    }

    #[test]
    fn hotkey_runtime_discards_short_tap_wal() {
        let app_data = tmp();
        let mut runtime = HotkeyRuntime::new_wal_only(&app_data).unwrap();

        runtime
            .handle_signal(hotkeys::Signal::Press { at_ms: 0 })
            .unwrap();
        let id = runtime.recorder.active_session_id().unwrap();
        let path = app_data.join("sessions").join(format!("{}.wav", id.0));
        assert!(path.exists());

        assert_eq!(
            runtime
                .handle_signal(hotkeys::Signal::Release { at_ms: 100 })
                .unwrap(),
            None
        );

        assert!(runtime.recorder.active_session_id().is_none());
        assert!(!path.exists());
        assert!(runtime.history.get_session(id).unwrap().is_none());
        assert!(runtime.history.events_for_session(id).unwrap().is_empty());
        let _ = std::fs::remove_dir_all(app_data);
    }

    #[test]
    fn capture_limit_is_session_bound_and_preserves_the_override_and_tail() {
        use hotkeys::{CaptureState, Signal};
        for mode in [
            settings::HotkeyModeSetting::Toggle,
            settings::HotkeyModeSetting::PushToTalk,
        ] {
            let root = tmp();
            let seen = Arc::new(Mutex::new(Vec::new()));
            let mut rt = HotkeyRuntime::new_wal_only(&root)
                .unwrap()
                .with_processor(Box::new(ScriptedProcessor::new(seen.clone())));
            rt.set_hotkey_mode(mode, settings::CaptureSettings::default())
                .unwrap();
            rt.handle_signal(Signal::Press { at_ms: 0 }).unwrap();
            let cancelled = rt.recorder.active_session_id().unwrap();
            rt.handle_signal(Signal::Chord { at_ms: 10 }).unwrap();
            rt.handle_shortcut_signal(
                HotkeyShortcutRole::CleanupOverride,
                Signal::Press { at_ms: 100 },
            )
            .unwrap();
            let active = rt.recorder.active_session_id().unwrap();
            let limit = 100 + hotkeys::control::CONTROL_CAPTURE_LIMIT_MS;
            assert!(rt.stop_at_limit(cancelled, limit).is_none());
            assert_eq!(
                rt.stop_at_limit(active, limit).unwrap().0,
                Some(limit + 300)
            );
            assert!(rt.stop_at_limit(active, limit).is_none());
            assert!(matches!(
                rt.coordinator.state(),
                CaptureState::Finalizing { .. }
            ));
            rt.handle_signal(Signal::Tick { at_ms: limit + 300 })
                .unwrap();
            assert!(rt.is_idle());
            assert_eq!(*seen.lock().unwrap(), vec![CleanupDial::Raw]);
            assert!(rt.history.session_has_audio(active).unwrap());
            drop(rt);
            let _ = std::fs::remove_dir_all(root);
        }
    }

    #[test]
    fn tail_is_run_exactly_once_if_the_worker_cannot_start() {
        let count = std::cell::Cell::new(0);
        launch_tail(
            || count.set(count.get() + 1),
            |_| Err(std::io::ErrorKind::WouldBlock.into()),
        );
        assert_eq!(count.get(), 1);
        launch_tail(
            || count.set(count.get() + 1),
            |job| {
                job();
                Ok(())
            },
        );
        assert_eq!(count.get(), 2);
    }

    #[test]
    fn control_stop_waits_for_a_busy_recorder_and_ends_a_short_toggle() {
        use hotkeys::{ControlCommand, Signal};
        let root = tmp();
        let mut rt = HotkeyRuntime::new_wal_only(&root).unwrap();
        let capsule = rt.capsule_state.clone();
        rt.set_hotkey_mode(
            settings::HotkeyModeSetting::Toggle,
            settings::CaptureSettings::default(),
        )
        .unwrap();
        rt.handle_signal(Signal::Press { at_ms: 0 }).unwrap();
        let rt = Arc::new(Mutex::new(rt));
        for (command, expected) in [
            (ControlCommand::Toggle, "recording"),
            (ControlCommand::Stop, "idle"),
        ] {
            let poll = rt.lock().unwrap();
            let writer = rt.clone();
            let mirror = Arc::clone(&capsule);
            let (tx, rx) = std::sync::mpsc::channel();
            let worker = std::thread::spawn(move || {
                control_step_on_wait(&writer, &mirror, command, 20, || tx.send(()).unwrap())
                    .unwrap()
                    .1
            });
            rx.recv_timeout(Duration::from_secs(2)).unwrap();
            drop(poll);
            assert_eq!(worker.join().unwrap(), expected);
        }
        assert!(rt.lock().unwrap().is_idle());
        drop(rt);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn capture_errors_leave_a_sanitized_terminal_state_and_preserve_recoverable_audio() {
        struct Failure;
        impl pipeline::CaptureProcessor for Failure {
            fn set_cleanup_dial(&mut self, _: CleanupDial) {}
            fn process_capture(
                &mut self,
                _: &audio::CaptureSessionSummary,
            ) -> Result<Vec<events::SessionEvent>, pipeline::PipelineError> {
                Err(audio::wal::WalError::NotRecoverable("private-path".into()).into())
            }
        }
        let root = tmp();
        let mut rt = HotkeyRuntime::new_wal_only(&root)
            .unwrap()
            .with_processor(Box::new(Failure));
        std::fs::write(root.join("sessions"), b"blocked").unwrap();
        assert!(rt
            .handle_signal(hotkeys::Signal::Press { at_ms: 0 })
            .is_err());
        assert!(rt.is_idle());
        let error = rt.capsule_state.snapshot(current_unix_ms());
        assert_eq!(error.state, "error");
        assert!(!error.reason.unwrap().contains(root.to_str().unwrap()));
        std::fs::remove_file(root.join("sessions")).unwrap();
        rt.handle_signal(hotkeys::Signal::Press { at_ms: 10 })
            .unwrap();
        let id = rt.recorder.active_session_id().unwrap();
        rt.handle_signal(hotkeys::Signal::Release { at_ms: 400 })
            .unwrap();
        rt.handle_signal(hotkeys::Signal::Tick { at_ms: 700 })
            .unwrap();
        let error = rt.capsule_state.snapshot(current_unix_ms());
        assert_eq!(error.state, "error");
        assert!(!error.reason.unwrap().contains("private-path"));
        assert!(rt.is_idle());
        let row = rt.history.get_session(id).unwrap().unwrap();
        assert!(Path::new(&row.audio_path.unwrap()).exists());
        assert!(!row.failure.unwrap().error.contains("private-path"));
        drop(rt);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn confirmed_delivery_remains_sent_when_history_cannot_commit() {
        for (ephemeral, should_send, blocked) in [
            (true, true, "audio_persisted"),
            (false, true, "audio_persisted"),
            (true, true, "raw_final"),
            (false, true, "raw_final"),
            (true, false, "raw_final"),
        ] {
            let root = tmp();
            let delivered = Arc::new(Mutex::new(Vec::new()));
            let mut rt = HotkeyRuntime::new_wal_only(&root)
                .unwrap()
                .with_target_resolver(Box::new(QueueTargetResolver::new(vec![session_target(
                    detected_app(),
                    CleanupDial::Light,
                )])))
                .with_processor(Box::new(ScriptedProcessor::new(Default::default())))
                .with_injector(Box::new(if should_send {
                    TestInjector::native(delivered.clone())
                } else {
                    TestInjector::no_target()
                }));
            rt.ephemeral_wal_enabled = ephemeral;
            rt.handle_signal(hotkeys::Signal::Press { at_ms: 0 })
                .unwrap();
            let id = rt.recorder.active_session_id().unwrap();
            // Force a local write failure at a specific point in the event stream.
            rusqlite::Connection::open(root.join(history::HISTORY_DB_FILE))
                .unwrap()
                .execute_batch(&format!(
                    "CREATE TRIGGER fail_history BEFORE INSERT ON session_events
                            WHEN NEW.event_type = '{blocked}'
                            BEGIN SELECT RAISE(ABORT, 'sensitive storage details'); END;",
                ))
                .unwrap();
            rt.handle_signal(hotkeys::Signal::Release { at_ms: 400 })
                .unwrap();
            let finalization = rt.handle_signal(hotkeys::Signal::Tick { at_ms: 700 });
            let snap = rt.capsule_state.snapshot(current_unix_ms());
            if should_send {
                finalization.unwrap();
                assert_eq!(*delivered.lock().unwrap(), vec!["Hello captain."]);
                assert!(rt.take_first_dictation_completion());
                assert_eq!(snap.state, "delivered");
                assert_eq!(
                    snap.reason.as_deref(),
                    Some("Sent. Could not save complete history.")
                );
                assert!(rt.history.list_held_sessions(1).unwrap().is_empty());
                assert_eq!(
                    rt.history.get_session(id).unwrap().unwrap().injected_method,
                    Some(InjectMethod::Native)
                );
            } else {
                assert!(finalization.is_err());
                assert!(delivered.lock().unwrap().is_empty());
                assert_eq!(snap.state, "error");
                assert!(!rt.take_first_dictation_completion());
            }
            assert_eq!(
                root.join("sessions").join(format!("{}.wav", id.0)).exists(),
                !should_send || !ephemeral
            );
            drop(rt);
            if !ephemeral && blocked == "audio_persisted" {
                rusqlite::Connection::open(root.join(history::HISTORY_DB_FILE))
                    .unwrap()
                    .execute_batch("DROP TRIGGER fail_history")
                    .unwrap();
                let mut store = history::HistoryStore::open(&root).unwrap();
                assert_eq!(recover_history_audio(&mut store, &root).unwrap(), 1);
                let row = store.get_session(id).unwrap().unwrap();
                assert!(row.audio_path.is_some() && row.failure.is_none());
                assert_eq!(row.injected_method, Some(InjectMethod::Native));
                assert_eq!(recover_history_audio(&mut store, &root).unwrap(), 0);
            }
            let _ = std::fs::remove_dir_all(root);
        }
    }

    #[test]
    fn secure_start_stays_private_after_focus_changes_or_finalization_fails() {
        for fail_finalize in [false, true] {
            let root = tmp();
            let delivered = Arc::new(Mutex::new(Vec::new()));
            let mut secure = TestInjector::native(delivered.clone());
            secure.field = inject::FieldKind::Secure;
            let mut rt = HotkeyRuntime::new_wal_only(&root)
                .unwrap()
                .with_target_resolver(Box::new(QueueTargetResolver::new(vec![session_target(
                    detected_app(),
                    CleanupDial::Light,
                )])))
                .with_processor(Box::new(ScriptedProcessor::new(Default::default())))
                .with_injector(Box::new(secure));
            rt.handle_signal(hotkeys::Signal::Press { at_ms: 0 })
                .unwrap();
            let id = rt.recorder.active_session_id().unwrap();
            let marker = audio_cleanup_marker(rt.recorder.sessions_dir(), id);
            assert!(marker.exists());
            assert!(rt.history.get_session(id).unwrap().is_none());
            rt.injector = Box::new(TestInjector::native(delivered.clone()));
            rt.handle_signal(hotkeys::Signal::Release { at_ms: 400 })
                .unwrap();
            if fail_finalize {
                // Lose the writer but leave the WAV, as for a failed drain.
                rt.recorder = audio::WalCaptureRuntime::new_wal_only(&root);
            }
            let result = rt.handle_signal(hotkeys::Signal::Tick { at_ms: 700 });
            assert_eq!(result.is_err(), fail_finalize);
            assert!(rt.is_idle() && delivered.lock().unwrap().is_empty());
            assert!(!marker.exists());
            assert!(!root.join("sessions").join(format!("{}.wav", id.0)).exists());
            assert!(rt.history.get_session(id).unwrap().is_none());
            assert_eq!(
                rt.capsule_state.snapshot(current_unix_ms()).state,
                if fail_finalize { "error" } else { "refused" }
            );
            drop(rt);
            let _ = std::fs::remove_dir_all(root);
        }
    }

    #[test]
    fn secure_preview_stays_private_after_returning_to_the_editor_or_restarting() {
        for restart in [false, true] {
            let root = tmp();
            let delivered = Arc::new(Mutex::new(Vec::new()));
            let mut rt = HotkeyRuntime::new_wal_only(&root)
                .unwrap()
                .with_target_resolver(Box::new(QueueTargetResolver::new(vec![session_target(
                    detected_app(),
                    CleanupDial::Light,
                )])))
                .with_processor(Box::new(ScriptedProcessor::new(Default::default())))
                .with_injector(Box::new(TestInjector::native(delivered.clone())));
            rt.capsule_state.preview.set_enabled(true);
            rt.handle_signal(hotkeys::Signal::Press { at_ms: 0 })
                .unwrap();
            let id = rt.recorder.active_session_id().unwrap();
            let marker = audio_cleanup_marker(rt.recorder.sessions_dir(), id);
            let wav = root.join("sessions").join(format!("{}.wav", id.0));
            assert!(!marker.exists());
            let mut secure = TestInjector::native(delivered.clone());
            secure.field = inject::FieldKind::Secure;
            rt.capsule_state.preview.run_pending_until_refusal(
                &mut QueueTargetResolver::new(vec![session_target(
                    other_app(),
                    CleanupDial::Light,
                )]),
                &secure,
            );
            assert!(marker.exists() && wav.exists());
            rt.capsule_state.preview.set_enabled(false);
            if restart {
                drop(rt);
                let mut store = history::HistoryStore::open(&root).unwrap();
                assert_eq!(recover_history_audio(&mut store, &root).unwrap(), 0);
                assert!(store.get_session(id).unwrap().is_none());
            } else {
                rt.handle_signal(hotkeys::Signal::Release { at_ms: 400 })
                    .unwrap();
                rt.handle_signal(hotkeys::Signal::Tick { at_ms: 700 })
                    .unwrap();
                let snap = rt.capsule_state.snapshot(current_unix_ms());
                assert_eq!(snap.state, "refused");
                assert_eq!(snap.utterance_id, Some(id.0.to_string()));
                assert!(snap.expires_at_ms.is_some());
                assert!(rt.history.get_session(id).unwrap().is_none());
                drop(rt);
            }
            assert!(delivered.lock().unwrap().is_empty());
            assert!(!marker.exists() && !wav.exists());
            let _ = std::fs::remove_dir_all(root);
        }
    }

    #[test]
    fn secure_refusal_without_committed_words_has_no_keep_action_or_timer() {
        let root = tmp();
        let mut secure = TestInjector::native(Default::default());
        secure.field = inject::FieldKind::Secure;
        let mut rt = HotkeyRuntime::new_wal_only(&root)
            .unwrap()
            .with_injector(Box::new(secure));
        rt.capsule_state.preview.set_enabled(true);
        rt.handle_signal(hotkeys::Signal::Press { at_ms: 0 })
            .unwrap();
        let id = rt.recorder.active_session_id().unwrap();
        rt.handle_signal(hotkeys::Signal::Release { at_ms: 400 })
            .unwrap();
        rt.handle_signal(hotkeys::Signal::Tick { at_ms: 700 })
            .unwrap();
        let snap = rt.capsule_state.snapshot(current_unix_ms());
        assert_eq!(snap.state, "refused");
        assert!(snap.utterance_id.is_none() && snap.expires_at_ms.is_none());
        assert!(rt
            .capsule_state
            .transient_refused
            .lock()
            .unwrap()
            .is_empty());
        assert!(rt.history.get_session(id).unwrap().is_none());
        drop(rt);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn later_secure_probes_are_terminal_but_ordinary_insert_failure_remains_recoverable() {
        #[derive(Clone, Copy, PartialEq)]
        enum Probe {
            Capabilities,
            Native,
            PartialNative,
            NewApp,
            OrdinaryFailure,
        }
        struct Backend(Probe, std::cell::Cell<usize>);
        impl inject::TextInjector for Backend {
            fn capture_window(&self) -> inject::WindowBinding {
                inject::WindowBinding::test_window()
            }
            fn focused_field(&self) -> inject::FieldKind {
                self.1.set(self.1.get() + 1);
                if self.0 == Probe::NewApp && self.1.get() == 5 {
                    return inject::FieldKind::Secure;
                }
                inject::FieldKind::Editable
            }
            fn caps(&self) -> inject::InjectorCaps {
                inject::InjectorCaps {
                    native_text_insert: true,
                    keystroke: inject::KeystrokeChannel::MacOsEvent,
                    clipboard: true,
                }
            }
            fn checked_caps(
                &self,
                _: inject::UnknownFieldPolicy,
            ) -> Result<inject::InjectorCaps, inject::InjectError> {
                if self.0 == Probe::Capabilities {
                    return Err(inject::InjectError::SecureField);
                }
                Ok(self.caps())
            }
            fn insert_native(&mut self, _: &str) -> Result<(), inject::InjectError> {
                match self.0 {
                    Probe::Native => Err(inject::InjectError::SecureField),
                    Probe::PartialNative => Err(inject::InjectError::PartialSecureField),
                    Probe::OrdinaryFailure => {
                        Err(inject::InjectError::Message("target offline".into()))
                    }
                    _ => {
                        panic!("a refused capability or changed target must never reach insertion")
                    }
                }
            }
            fn synth_text(&mut self, _: &str) -> Result<(), inject::InjectError> {
                panic!("unexpected fallback")
            }
            fn paste_clipboard(&mut self, _: &str) -> Result<(), inject::InjectError> {
                panic!("unexpected fallback")
            }
        }
        for probe in [
            Probe::Capabilities,
            Probe::Native,
            Probe::PartialNative,
            Probe::NewApp,
            Probe::OrdinaryFailure,
        ] {
            let root = tmp();
            let current = if probe == Probe::NewApp {
                other_app()
            } else {
                detected_app()
            };
            let mut rt = HotkeyRuntime::new_wal_only(&root)
                .unwrap()
                .with_target_resolver(Box::new(QueueTargetResolver::new(vec![
                    session_target(detected_app(), CleanupDial::Light),
                    session_target(current, CleanupDial::Light),
                ])))
                .with_processor(Box::new(ScriptedProcessor::new(Default::default())))
                .with_injector(Box::new(Backend(probe, std::cell::Cell::new(0))));
            rt.handle_signal(hotkeys::Signal::Press { at_ms: 0 })
                .unwrap();
            let id = rt.recorder.active_session_id().unwrap();
            rt.handle_signal(hotkeys::Signal::Release { at_ms: 400 })
                .unwrap();
            rt.handle_signal(hotkeys::Signal::Tick { at_ms: 700 })
                .unwrap();
            let snap = rt.capsule_state.snapshot(current_unix_ms());
            let row = rt.history.get_session(id).unwrap();
            let wav = root.join("sessions").join(format!("{}.wav", id.0));
            if probe == Probe::OrdinaryFailure {
                let row = row.unwrap();
                assert_eq!(row.failure.unwrap().stage, events::Stage::Inject);
                assert!(row.raw_text.is_some() && row.clean_text.is_some() && wav.exists());
                assert_eq!(snap.state, "error");
            } else {
                assert!(row.is_none() && !wav.exists());
                assert_eq!(snap.state, "refused");
                assert!(snap.text.is_none() && snap.raw_text.is_none());
                let kept = rt
                    .capsule_state
                    .resolve_transient_recovery(
                        &id.0.to_string(),
                        RecoveryAction::Keep,
                        current_unix_ms(),
                    )
                    .unwrap();
                assert!(!kept.text.is_empty());
                assert_eq!(kept.target_app.is_none(), probe == Probe::PartialNative);
                assert_eq!(
                    kept.target_identity.is_none(),
                    probe == Probe::PartialNative
                );
            }
            drop(rt);
            let _ = std::fs::remove_dir_all(root);
        }
    }

    #[test]
    fn late_secure_field_refusal_never_commits_transcript_before_the_last_probe() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        struct LateSecure(Arc<AtomicUsize>, PathBuf);
        impl inject::TextInjector for LateSecure {
            fn capture_window(&self) -> inject::WindowBinding {
                inject::WindowBinding::test_window()
            }
            fn focused_field(&self) -> inject::FieldKind {
                // Start, release, tail and pre-persist probes all pass.
                // The final delivery probe alone sees the protected field.
                if self.0.fetch_add(1, Ordering::Relaxed) < 4 {
                    return inject::FieldKind::Editable;
                }
                // Verify that no transcript was written and then deleted.
                let store = history::HistoryStore::open(&self.1).unwrap();
                let rows = store.list_recent(1).unwrap();
                assert_eq!(rows[0].event_count, 1);
                assert!(rows[0].raw_text.is_none() && rows[0].clean_text.is_none());
                inject::FieldKind::Secure
            }
            fn caps(&self) -> inject::InjectorCaps {
                panic!("secure field")
            }
            fn insert_native(&mut self, _: &str) -> Result<(), inject::InjectError> {
                panic!("secure field")
            }
            fn synth_text(&mut self, _: &str) -> Result<(), inject::InjectError> {
                panic!("secure field")
            }
        }
        let root = tmp();
        let probes = Arc::new(AtomicUsize::new(0));
        let mut rt = HotkeyRuntime::new_wal_only(&root)
            .unwrap()
            .with_target_resolver(Box::new(QueueTargetResolver::new(vec![session_target(
                detected_app(),
                CleanupDial::Light,
            )])))
            .with_processor(Box::new(ScriptedProcessor::new(Default::default())))
            .with_injector(Box::new(LateSecure(probes.clone(), root.clone())));
        rt.capsule_state.preview.set_enabled(true);
        rt.handle_signal(hotkeys::Signal::Press { at_ms: 0 })
            .unwrap();
        assert_eq!(probes.load(Ordering::Relaxed), 1, "share one start verdict");
        let id = rt.recorder.active_session_id().unwrap();
        rt.handle_signal(hotkeys::Signal::Release { at_ms: 400 })
            .unwrap();
        rt.handle_signal(hotkeys::Signal::Tick { at_ms: 700 })
            .unwrap();
        assert!(!root.join("sessions").join(format!("{}.wav", id.0)).exists());
        assert!(rt.history.events_for_session(id).unwrap().is_empty());
        assert!(rt.history.list_held_sessions(1).unwrap().is_empty());
        let now = current_unix_ms();
        let snap = rt.capsule_state.snapshot(now);
        assert_eq!(snap.state, "refused");
        assert!(snap.text.is_none() && snap.raw_text.is_none());
        assert!(rt.capsule_state.list_transient(now).is_empty());
        assert_eq!(
            rt.capsule_state.snapshot(now + SECURE_REFUSAL_TTL_MS).state,
            "idle"
        );
        drop(rt);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn secure_field_refusal_never_persists_transcript_or_wal_to_disk() {
        let app_data = tmp();
        let delivered = Arc::new(Mutex::new(Vec::new()));
        let seen_dials = Arc::new(Mutex::new(Vec::new()));
        let secure_injector = TestInjector {
            caps: inject::InjectorCaps {
                native_text_insert: true,
                keystroke: inject::KeystrokeChannel::None,
                clipboard: false,
            },
            field: inject::FieldKind::Secure,
            delivered: Arc::clone(&delivered),
        };
        let mut runtime = HotkeyRuntime::new_wal_only(&app_data)
            .unwrap()
            .with_target_resolver(Box::new(profiles::SessionTargetResolver::new(
                profiles::StaticFrontmostAppDetector::new(detected_app()),
                matching_profiles(CleanupDial::Light),
            )))
            .with_processor(Box::new(ScriptedProcessor::new(Arc::clone(&seen_dials))))
            .with_injector(Box::new(secure_injector));

        runtime
            .handle_signal(hotkeys::Signal::Press { at_ms: 0 })
            .unwrap();
        let id = runtime.recorder.active_session_id().unwrap();
        let wal_path = app_data.join("sessions").join(format!("{}.wav", id.0));
        assert!(wal_path.exists());

        runtime
            .handle_signal(hotkeys::Signal::Release { at_ms: 400 })
            .unwrap();
        runtime
            .handle_signal(hotkeys::Signal::Tick { at_ms: 700 })
            .unwrap();

        // 1. Nothing was typed into the password field.
        assert!(delivered.lock().unwrap().is_empty());
        // 2. WAL audio file was immediately zeroized & unlinked.
        assert!(!wal_path.exists());
        // 3. ZERO transcript or session events exist in SQLite!
        assert!(runtime.history.get_session(id).unwrap().is_none());
        assert!(runtime.history.events_for_session(id).unwrap().is_empty());
        // 4. Utterance lives ONLY in the 15-second transient in-memory buffer.
        let now_ms = current_unix_ms();
        let snap = runtime.capsule_state.snapshot(now_ms);
        assert_eq!(snap.state, "refused");
        assert_eq!(snap.reason.as_deref(), Some("secure_field"));
        assert!(snap.text.is_none() && snap.raw_text.is_none());
        assert!(snap.expires_at_ms.is_some());

        let transient = runtime.capsule_state.list_transient(now_ms);
        assert!(transient.is_empty());
        assert!(runtime
            .capsule_state
            .resolve_transient_recovery(&id.0.to_string(), RecoveryAction::Copy, now_ms)
            .is_none());
        assert_eq!(
            runtime
                .capsule_state
                .transient_refused
                .lock()
                .unwrap()
                .len(),
            1
        );

        // 5. Expires cleanly after 15 seconds.
        let expired = runtime
            .capsule_state
            .list_transient(now_ms + SECURE_REFUSAL_TTL_MS + 1);
        assert!(expired.is_empty());
        assert_eq!(
            runtime
                .capsule_state
                .snapshot(now_ms + SECURE_REFUSAL_TTL_MS + 1)
                .state,
            "idle"
        );
        let _ = std::fs::remove_dir_all(app_data);
    }

    #[test]
    fn refusal_disappears_unless_explicitly_kept() {
        let store = Arc::new(CapsuleStateStore::default());
        let now = any_unix_ms();
        for id in ["keep", "expire"] {
            let snap = store.record_transient_refusal(HeldUtteranceDto {
                id: id.into(),
                text: "secret".into(),
                raw_text: "raw".into(),
                reason: "secure_field".into(),
                status: "refused".into(),
                created_at_ms: now,
                expires_at_ms: Some(now + SECURE_REFUSAL_TTL_MS),
                transient_only: true,
                target_app: None,
                target_identity: None,
            });
            assert!(snap.text.is_none() && snap.raw_text.is_none());
        }
        assert!(store.list_transient(now).is_empty());
        assert!(store
            .resolve_transient_recovery("keep", RecoveryAction::Insert, now)
            .is_none());
        let entry = store
            .resolve_transient_recovery("keep", RecoveryAction::Keep, now)
            .unwrap();
        assert_eq!(
            store.resolve_transient_recovery("keep", RecoveryAction::Keep, now),
            Some(entry.clone())
        );
        assert_eq!(entry.text, "secret");
        store.expire_refusal("keep");
        store.expire_refusal("expire");
        assert_eq!(store.snapshot(now).state, "idle");
        assert_eq!(
            store.list_transient(now + SECURE_REFUSAL_TTL_MS),
            vec![entry]
        );
        assert!(store
            .resolve_transient_recovery("expire", RecoveryAction::Keep, now)
            .is_none());
        assert!(store
            .resolve_transient_recovery("keep", RecoveryAction::Insert, now)
            .is_some());
        assert_eq!(store.list_transient(now).len(), 1);
    }

    #[test]
    fn retry_expires_and_does_not_invent_microphone_access() {
        assert!(!retry_fresh(None, 10));
        assert!(!retry_fresh(Some(100), 99));
        assert!(retry_fresh(Some(100), 1600));
        assert!(!retry_fresh(Some(100), 1601));
        let state = RuntimeSnapshot::default();
        state.mark_retry_delivered();
        let proof = state.snapshot().settings.first_run;
        assert!(proof.delivery_observed);
        assert!(!proof.microphone_permission_ready);
        assert!(!proof.first_dictation_completed);
    }

    #[test]
    fn partial_retry_keeps_a_copy_but_cannot_be_inserted_twice() {
        struct Partial;
        impl inject::TextInjector for Partial {
            fn caps(&self) -> inject::InjectorCaps {
                inject::InjectorCaps {
                    native_text_insert: true,
                    keystroke: inject::KeystrokeChannel::None,
                    clipboard: false,
                }
            }
            fn focused_field(&self) -> inject::FieldKind {
                inject::FieldKind::Editable
            }
            fn insert_native(&mut self, _: &str) -> Result<(), inject::InjectError> {
                Err(inject::InjectError::PartialSecureField)
            }
            fn synth_text(&mut self, _: &str) -> Result<(), inject::InjectError> {
                unreachable!()
            }
        }
        let store = Arc::new(CapsuleStateStore::default());
        let now = any_unix_ms();
        store.record_transient_refusal(HeldUtteranceDto {
            id: "transient".into(),
            text: "in memory".into(),
            raw_text: "in memory".into(),
            reason: "secure_field".into(),
            status: "refused".into(),
            created_at_ms: now,
            expires_at_ms: Some(now + SECURE_REFUSAL_TTL_MS),
            transient_only: true,
            target_app: Some(detected_app().name),
            target_identity: Some(detected_app()),
        });
        let entry = store
            .resolve_transient_recovery("transient", RecoveryAction::Keep, now)
            .unwrap();
        // No pin after restart and the same app's other window both fail closed.
        let sent = Arc::new(Mutex::new(Vec::new()));
        let mut native = TestInjector::native(sent.clone());
        assert!(retry_transient(&store, &entry, &mut native).is_err());
        let pin = inject::WindowBinding::test_window();
        store.remember_window(&entry.id, &pin);
        pin.set_current(false);
        assert!(retry_transient(&store, &entry, &mut native).is_err());
        assert!(sent.lock().unwrap().is_empty());
        pin.set_current(true);
        assert!(retry_transient(&store, &entry, &mut TestInjector::no_target()).is_err());
        assert!(store.list_transient(now)[0].target_identity.is_some());
        assert!(retry_transient(&store, &entry, &mut Partial).is_err());
        let copy = store
            .resolve_transient_recovery("transient", RecoveryAction::Copy, now)
            .unwrap();
        assert_eq!(copy.text, "in memory");
        assert_eq!(copy.reason, "delivery_unconfirmed");
        assert!(copy.target_identity.is_none() && copy.target_app.is_none());
        let root = tmp();
        let mut db = history::HistoryStore::open(&root).unwrap();
        let id = events::SessionId::new(ulid::Ulid::new());
        db.record_event(&events::SessionEvent::Held {
            id,
            reason: HoldReason::FocusChanged,
        })
        .unwrap();
        assert!(retry_held_insert(&mut db, id, "once", &mut Partial, true, || true).is_err());
        assert!(db.list_held_sessions(1).unwrap().is_empty());
        assert!(db.get_session(id).unwrap().unwrap().failure.is_some());
        drop(db);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn retry_requires_a_known_matching_app_identity() {
        let editor = detected_app();
        let mut other = editor.clone();
        other.id.push_str("-other");
        let unknown = profiles::unknown_app_ref();
        assert!(retry_target_matches(Some(&editor), Some(&editor)));
        assert!(!retry_target_matches(Some(&editor), Some(&other)));
        assert!(!retry_target_matches(Some(&editor), None));
        assert!(!retry_target_matches(None, Some(&editor)));
        assert!(!retry_target_matches(Some(&unknown), Some(&unknown)));
    }

    #[test]
    fn second_desktop_cannot_sweep_an_active_recording_but_restart_can_recover() {
        let root = tmp();
        let first = history::DesktopOwner::acquire(&root).unwrap();
        let id = events::SessionId::new(ulid::Ulid::new());
        let sessions = root.join("sessions");
        let writer = audio::wal::WalWriter::create(&sessions, &id.0.to_string()).unwrap();
        assert!(exclude_from_recovery(&sessions, id));
        let mut history = history::HistoryStore::open(&root).unwrap();
        assert!(history::DesktopOwner::acquire(&root).is_err());
        assert!(history::DesktopOwner::acquire(&root).is_err());
        let path = writer.finalize().unwrap();
        assert!(path.exists());
        drop(first);
        let next = history::DesktopOwner::acquire(&root).unwrap();
        recover_history_audio(&mut history, &root).unwrap();
        assert!(!path.exists());
        drop(next);
        drop(history);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn held_retry_claim_survives_restart_without_offering_a_duplicate() {
        let root = tmp();
        let id = events::SessionId::new(ulid::Ulid::new());
        let mut store = history::HistoryStore::open(&root).unwrap();
        store
            .record_events(&[
                events::SessionEvent::RawFinal {
                    id,
                    text: "original".into(),
                },
                events::SessionEvent::Held {
                    id,
                    reason: HoldReason::FocusChanged,
                },
            ])
            .unwrap();
        assert_eq!(
            store.claim_held_retry(id).unwrap(),
            Some(HoldReason::FocusChanged)
        );
        let other = history::HistoryStore::open(&root).unwrap();
        assert_eq!(other.claim_held_retry(id).unwrap(), None);
        drop(other);
        drop(store);
        let reopened = history::HistoryStore::open(&root).unwrap();
        assert!(reopened.list_held_sessions(1).unwrap().is_empty());
        let row = reopened.get_session(id).unwrap().unwrap();
        assert_eq!(row.raw_text.as_deref(), Some("original"));
        assert!(row.failure.unwrap().error.contains("unconfirmed"));
        drop(reopened);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn retry_confirmation_failure_does_not_repeat_the_insertion_or_keep_ephemeral_audio() {
        for ephemeral in [true, false] {
            let root = tmp();
            let id = events::SessionId::new(ulid::Ulid::new());
            let mut store = history::HistoryStore::open(&root).unwrap();
            let path = audio::wal::WalWriter::create(&root.join("sessions"), &id.0.to_string())
                .unwrap()
                .finalize()
                .unwrap();
            store
                .record_events(&[
                    events::SessionEvent::AudioPersisted {
                        id,
                        wal_path: path.display().to_string(),
                    },
                    events::SessionEvent::Held {
                        id,
                        reason: HoldReason::FocusChanged,
                    },
                ])
                .unwrap();
            rusqlite::Connection::open(store.path().unwrap())
                .unwrap()
                .execute_batch(
                    "CREATE TRIGGER fail_confirm BEFORE INSERT ON session_events
                 WHEN NEW.event_type = 'injected' BEGIN SELECT RAISE(ABORT, 'test'); END;",
                )
                .unwrap();
            let sent = Arc::new(Mutex::new(Vec::new()));
            let mut injector = TestInjector::native(Arc::clone(&sent));
            let warning =
                retry_held_insert(&mut store, id, "once", &mut injector, ephemeral, || true)
                    .unwrap();
            assert!(warning.unwrap().starts_with("Sent."));
            drop(store);
            let mut reopened = history::HistoryStore::open(&root).unwrap();
            assert_eq!(
                reopened.get_session(id).unwrap().unwrap().injected_method,
                Some(InjectMethod::Native)
            );
            assert!(reopened.list_held_sessions(1).unwrap().is_empty());
            assert!(
                retry_held_insert(&mut reopened, id, "once", &mut injector, ephemeral, || true)
                    .is_err()
            );
            assert_eq!(*sent.lock().unwrap(), vec!["once"]);
            assert_eq!(path.exists(), !ephemeral);
            drop(reopened);
            std::fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn held_retry_deletes_only_on_success_and_respects_playback_retention() {
        for ephemeral in [true, false] {
            let root = tmp();
            let mut store = history::HistoryStore::open(&root).unwrap();
            let id = events::SessionId::new(ulid::Ulid::new());
            let path = audio::wal::WalWriter::create(&root.join("sessions"), &id.0.to_string())
                .unwrap()
                .finalize()
                .unwrap();
            store
                .record_events(&[
                    events::SessionEvent::AudioPersisted {
                        id,
                        wal_path: path.display().to_string(),
                    },
                    events::SessionEvent::Held {
                        id,
                        reason: HoldReason::FocusChanged,
                    },
                ])
                .unwrap();
            let mut unavailable = TestInjector::no_target();
            assert!(retry_held_insert(
                &mut store,
                id,
                "hello",
                &mut unavailable,
                ephemeral,
                || true
            )
            .is_err());
            assert!(path.exists());
            assert!(store.session_has_audio(id).unwrap());
            assert_eq!(store.list_held_sessions(1).unwrap().len(), 1);
            unavailable.field = inject::FieldKind::Editable;
            assert!(retry_held_insert(
                &mut store,
                id,
                "hello",
                &mut unavailable,
                ephemeral,
                || true
            )
            .is_err());
            assert_eq!(store.list_held_sessions(1).unwrap().len(), 1);

            let delivered = Arc::new(Mutex::new(Vec::new()));
            let mut target = TestInjector::native(Arc::clone(&delivered));
            assert!(
                retry_held_insert(&mut store, id, "hello", &mut target, ephemeral, || false)
                    .is_err()
            );
            assert!(delivered.lock().unwrap().is_empty());
            assert_eq!(store.list_held_sessions(1).unwrap().len(), 1);
            let reason =
                retry_held_insert(&mut store, id, "hello", &mut target, ephemeral, || true)
                    .unwrap();
            assert!(reason.is_none());
            assert_eq!(*delivered.lock().unwrap(), vec!["hello"]);
            assert!(discard_persisted_hold(&mut store, &root, &id.0.to_string()).is_err());
            assert!(store
                .get_session(id)
                .unwrap()
                .unwrap()
                .injected_method
                .is_some());
            assert_eq!(path.exists(), !ephemeral);
            assert_eq!(store.session_has_audio(id).unwrap(), !ephemeral);
            assert!(store.list_held_sessions(1).unwrap().is_empty());
            drop(store);
            let _ = std::fs::remove_dir_all(root);
        }
    }

    #[test]
    fn delivered_cleanup_refuses_another_sessions_recording_without_reoffering_insert() {
        let root = tmp();
        let mut store = history::HistoryStore::open(&root).unwrap();
        let id = events::SessionId::new(ulid::Ulid::new());
        let other = audio::wal::WalWriter::create(&root.join("sessions"), "other")
            .unwrap()
            .finalize()
            .unwrap();
        store
            .record_events(&[
                events::SessionEvent::AudioPersisted {
                    id,
                    wal_path: other.display().to_string(),
                },
                events::SessionEvent::Held {
                    id,
                    reason: HoldReason::NoTarget,
                },
            ])
            .unwrap();
        let mut injector = TestInjector::native(Arc::default());
        let reason =
            retry_held_insert(&mut store, id, "hello", &mut injector, true, || true).unwrap();
        assert!(reason.is_some());
        assert!(other.exists());
        let row = store.get_session(id).unwrap().unwrap();
        assert!(row.audio_path.is_some());
        assert_eq!(row.injected_method, Some(InjectMethod::Native));
        assert_eq!(row.held_reason, None);
        drop(store);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn ephemeral_wal_unlinks_audio_on_injected_by_default() {
        let app_data = tmp();
        let delivered = Arc::new(Mutex::new(Vec::new()));
        let seen_dials = Arc::new(Mutex::new(Vec::new()));
        let mut runtime = HotkeyRuntime::new_wal_only(&app_data)
            .unwrap()
            .with_target_resolver(Box::new(profiles::SessionTargetResolver::new(
                profiles::StaticFrontmostAppDetector::new(detected_app()),
                matching_profiles(CleanupDial::Light),
            )))
            .with_processor(Box::new(ScriptedProcessor::new(Arc::clone(&seen_dials))))
            .with_injector(Box::new(TestInjector::native(Arc::clone(&delivered))));

        assert!(runtime.ephemeral_wal_enabled);
        runtime
            .handle_signal(hotkeys::Signal::Press { at_ms: 0 })
            .unwrap();
        let id = runtime.recorder.active_session_id().unwrap();
        let wal_path = app_data.join("sessions").join(format!("{}.wav", id.0));
        assert!(wal_path.exists());

        runtime
            .handle_signal(hotkeys::Signal::Release { at_ms: 400 })
            .unwrap();
        runtime
            .handle_signal(hotkeys::Signal::Tick { at_ms: 700 })
            .unwrap();

        assert_eq!(*delivered.lock().unwrap(), vec!["Hello captain."]);
        assert!(!wal_path.exists(), "ephemeral WAL unlinked on Injected");
        let session = runtime.history.get_session(id).unwrap().unwrap();
        assert_eq!(session.audio_path, None);
        assert_eq!(session.injected_method, Some(InjectMethod::Native));
        let _ = std::fs::remove_dir_all(app_data);
    }
}
