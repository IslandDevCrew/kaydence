//! Permission & Hotkey Doctor + Redacted Diagnostics Exporter (D11).
//!
//! Privacy contract:
//! - `RedactedDiagnosticsBundle` exports ONLY coarse runtime readiness, OS/arch,
//!   engine/cleanup mode, hotkey backend, audio-device count, and scrubbed error
//!   codes.
//! - Zero audio samples, zero transcripts, zero Personal Lexicon terms, zero
//!   home-directory paths, and zero email addresses ever appear in the bundle.

use crate::settings::{AppSnapshot, FirstRunPermissionState, APP_NAME};
use serde::{Deserialize, Serialize};
use std::time::{SystemTime, UNIX_EPOCH};

pub const DIAGNOSTICS_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SystemDoctorReport {
    pub os: String,
    pub arch: String,
    pub default_hotkey: String,
    pub hotkey_registered: bool,
    pub hotkey_backend: String,
    pub fallback_hotkey: String,
    pub microphone_granted: bool,
    pub accessibility_granted: bool,
    pub delivery_observed: bool,
    pub secure_input_active: bool,
    pub ephemeral_wal_enabled: bool,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RedactedDiagnosticsBundle {
    pub generated_at: String,
    pub schema_version: u32,
    pub os: String,
    pub arch: String,
    pub app_version: String,
    pub active_engine: String,
    pub cleanup_mode: String,
    pub hotkey_backend: String,
    pub ephemeral_wal: bool,
    pub memory_policy: String,
    pub audio_device_count: usize,
    pub recent_error_codes: Vec<String>,
    pub privacy_attestation: String,
    pub json_payload: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct InnerDiagnosticsPayload<'a> {
    app_name: &'a str,
    generated_at: &'a str,
    schema_version: u32,
    os: &'a str,
    arch: &'a str,
    app_version: &'a str,
    active_engine: &'a str,
    cleanup_mode: &'a str,
    hotkey_backend: &'a str,
    ephemeral_wal: bool,
    memory_policy: &'a str,
    audio_device_count: usize,
    recent_error_codes: &'a [String],
    privacy_attestation: &'a str,
}

pub fn build_system_doctor_report(
    snapshot: &AppSnapshot,
    secure_input_active: bool,
) -> SystemDoctorReport {
    let os = std::env::consts::OS.to_string();
    let arch = std::env::consts::ARCH.to_string();
    let first_run = &snapshot.settings.first_run;

    #[cfg(target_os = "macos")]
    let (accessibility_granted, effective_secure_input) = {
        let tcc = crate::hotkeys::macos::preflight_tcc();
        (
            tcc.accessibility_trusted,
            secure_input_active || tcc.secure_input_active,
        )
    };
    #[cfg(not(target_os = "macos"))]
    let (accessibility_granted, effective_secure_input) = (
        focus_permission_proven(&os, &first_run.permission_requirements),
        secure_input_active,
    );

    let microphone_granted = first_run.microphone_permission_ready
        || first_run
            .permission_requirements
            .iter()
            .find(|req| req.id == "microphone")
            .is_some_and(|req| req.state == FirstRunPermissionState::Ready);

    let (hotkey_backend, fallback_hotkey, mut notes) = platform_hotkey_doctor_notes(snapshot);
    let default_hotkey = if hotkey_backend == "linux_wayland_compositor_ctl_socket" {
        "your desktop shortcut".to_string()
    } else {
        snapshot.settings.hotkey.primary_binding.clone()
    };
    if effective_secure_input {
        notes.push(
            "macOS Secure Event Input is currently active (e.g. a Terminal password prompt or password manager); dictation injection will fail closed into a 15-second transient refusal buffer."
                .to_string(),
        );
    }
    if let Some(err) = &first_run.hotkey_registration_error {
        notes.push(format!("Hotkey status: {}", scrub_sensitive_text(err)));
    }

    SystemDoctorReport {
        os,
        arch,
        default_hotkey,
        hotkey_registered: first_run.hotkey_registered,
        hotkey_backend,
        fallback_hotkey,
        microphone_granted,
        accessibility_granted,
        delivery_observed: first_run.delivery_observed,
        secure_input_active: effective_secure_input,
        ephemeral_wal_enabled: snapshot.settings.privacy.ephemeral_wal_enabled,
        notes,
    }
}

#[cfg(any(not(target_os = "macos"), test))]
fn focus_permission_proven(
    os: &str,
    requirements: &[crate::settings::FirstRunPermissionRequirement],
) -> bool {
    let id = match os {
        "windows" => "uia_focus",
        "linux" => "accessibility_bus",
        _ => return false,
    };
    requirements
        .iter()
        .any(|row| row.id == id && row.state == FirstRunPermissionState::Ready)
}

pub fn build_redacted_diagnostics_bundle(
    snapshot: &AppSnapshot,
    audio_device_count: usize,
) -> RedactedDiagnosticsBundle {
    let generated_at = format!("unix_ms:{}", current_unix_ms());
    let os = std::env::consts::OS.to_string();
    let arch = std::env::consts::ARCH.to_string();
    let app_version = env!("CARGO_PKG_VERSION").to_string();

    let first_run = &snapshot.settings.first_run;
    let active_engine = match (
        first_run.selected_asr_model_id.as_deref(),
        first_run.asr_runtime.lane.as_deref(),
    ) {
        (Some(model), Some(lane)) => format!("{model} ({lane})"),
        (Some(model), None) => model.to_string(),
        (None, _) => {
            format!("{:?}", snapshot.settings.engine.default_local_asr).to_ascii_lowercase()
        }
    };

    let cleanup_mode = match snapshot.settings.cleanup.default_dial {
        crate::events::CleanupDial::Raw => "raw".to_string(),
        crate::events::CleanupDial::Light => "light_span_crf".to_string(),
        crate::events::CleanupDial::Full => "full_local".to_string(),
    };

    let (hotkey_backend, _, _) = platform_hotkey_doctor_notes(snapshot);
    let ephemeral_wal = snapshot.settings.privacy.ephemeral_wal_enabled;
    let memory_policy = "idle_ttl_eviction_le_250mb".to_string();

    let mut recent_error_codes = Vec::new();
    if first_run.hotkey_registration_error.is_some() {
        recent_error_codes.push("E_HOTKEY_UNREGISTERED".to_string());
    }
    if first_run.model_readiness_error.is_some() {
        recent_error_codes.push("E_MODEL_NOT_READY".to_string());
    }
    if !first_run.asr_runtime.adapter_ready {
        recent_error_codes.push("E_ASR_WARMUP_PENDING".to_string());
    }

    let privacy_attestation = format!(
        "{APP_NAME} Redacted Diagnostics v{DIAGNOSTICS_SCHEMA_VERSION}: zero audio, zero transcripts, zero lexicon terms, zero user paths or emails."
    );

    let inner = InnerDiagnosticsPayload {
        app_name: APP_NAME,
        generated_at: &generated_at,
        schema_version: DIAGNOSTICS_SCHEMA_VERSION,
        os: &os,
        arch: &arch,
        app_version: &app_version,
        active_engine: &active_engine,
        cleanup_mode: &cleanup_mode,
        hotkey_backend: &hotkey_backend,
        ephemeral_wal,
        memory_policy: &memory_policy,
        audio_device_count,
        recent_error_codes: &recent_error_codes,
        privacy_attestation: &privacy_attestation,
    };
    let json_payload = serde_json::to_string_pretty(&inner).unwrap_or_else(|_| "{}".to_string());

    RedactedDiagnosticsBundle {
        generated_at,
        schema_version: DIAGNOSTICS_SCHEMA_VERSION,
        os,
        arch,
        app_version,
        active_engine,
        cleanup_mode,
        hotkey_backend,
        ephemeral_wal,
        memory_policy,
        audio_device_count,
        recent_error_codes,
        privacy_attestation,
        json_payload,
    }
}

/// Scrub filesystem home paths (`/Users/<name>/...`, `/home/<name>/...`,
/// `C:\Users\<name>\...`) and `@` email tokens from free-form diagnostic notes.
pub fn scrub_sensitive_text(input: &str) -> String {
    let mut tokens = Vec::new();
    for raw_word in input.split_whitespace() {
        if raw_word.contains('@') && raw_word.contains('.') {
            tokens.push("<redacted-email>".to_string());
            continue;
        }
        tokens.push(scrub_path_token(raw_word));
    }
    tokens.join(" ")
}

fn scrub_path_token(token: &str) -> String {
    let lower = token.to_ascii_lowercase();
    for prefix in ["/users/", "/home/", "c:\\users\\", "c:/users/"] {
        if let Some(pos) = lower.find(prefix) {
            let after = &token[pos + prefix.len()..];
            let rest = after
                .find(['/', '\\'])
                .map(|idx| &after[idx..])
                .unwrap_or("");
            return format!("{}<HOME>{rest}", &token[..pos]);
        }
    }
    token.to_string()
}

fn platform_hotkey_doctor_notes(snapshot: &AppSnapshot) -> (String, String, Vec<String>) {
    let primary = &snapshot.settings.hotkey.primary_binding;
    #[cfg(target_os = "macos")]
    {
        use crate::hotkeys::macos::{
            preflight_tcc, resolve_macos_hotkey_plan, MacHotkeyPlan, MacTapMode,
            MACOS_TCC_FALLBACK_PRIMARY,
        };
        let tcc = preflight_tcc();
        match resolve_macos_hotkey_plan(primary, tcc) {
            MacHotkeyPlan::NativeRightOption {
                mode: MacTapMode::ActiveSession,
            } => (
                "macos_cgeventtap_active_session".to_string(),
                MACOS_TCC_FALLBACK_PRIMARY.to_string(),
                vec![format!(
                    "Primary binding: {primary} via active session CGEventTap (ADR-0025; Accessibility TCC granted)."
                )],
            ),
            MacHotkeyPlan::NativeRightOption {
                mode: MacTapMode::ListenOnlySession,
            } => (
                "macos_cgeventtap_listen_only".to_string(),
                MACOS_TCC_FALLBACK_PRIMARY.to_string(),
                vec![format!(
                    "Primary binding: {primary} via listen-only CGEventTap (ADR-0025; Input Monitoring TCC granted)."
                )],
            ),
            MacHotkeyPlan::FallbackUntilTccGranted {
                fallback_primary,
                reason,
                ..
            } => (
                "macos_carbon_tcc_fallback".to_string(),
                fallback_primary.to_string(),
                vec![reason],
            ),
            MacHotkeyPlan::CarbonShortcut { binding } => (
                "macos_carbon_register_event_hotkey".to_string(),
                MACOS_TCC_FALLBACK_PRIMARY.to_string(),
                vec![format!(
                    "Primary binding: {binding} via TCC-free Carbon RegisterEventHotKey (ADR-0025)."
                )],
            ),
        }
    }
    #[cfg(not(target_os = "macos"))]
    desktop_hotkey_notes(
        std::env::consts::OS,
        primary,
        crate::hotkeys::control::is_wayland_session(),
    )
}

#[cfg(any(not(target_os = "macos"), test))]
fn desktop_hotkey_notes(os: &str, primary: &str, wayland: bool) -> (String, String, Vec<String>) {
    if os == "windows" && primary == crate::settings::DEFAULT_HOTKEY_BINDING {
        (
            "windows_raw_input_wm_input".to_string(),
            "Control+Space".to_string(),
            vec!["Right Alt uses Windows Raw Input. If you use AltGr for typing, try Control+Space instead.".into()],
        )
    } else if os == "linux" && wayland {
        let ctl = crate::hotkeys::control::ctl_command();
        (
            "linux_wayland_compositor_ctl_socket".to_string(),
            format!("{ctl} record toggle"),
            vec![
                "Wayland shortcuts are set in your desktop. The supplied Hyprland bindings use F10 to hold and Super+Alt+D to toggle.".into(),
                format!("With the app running, check the local connection using {ctl} record status."),
            ],
        )
    } else {
        (
            "global_shortcut_plugin".to_string(),
            if primary == "Control+Space" {
                "F13"
            } else {
                "Control+Space"
            }
            .into(),
            vec![format!("{primary} uses the system shortcut service.")],
        )
    }
}

fn current_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(u128::from(u64::MAX)) as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distinguishes_native_modifier_from_standard_shortcuts_and_wayland() {
        assert_eq!(
            desktop_hotkey_notes("windows", "RightAlt", false).0,
            "windows_raw_input_wm_input"
        );
        assert_eq!(
            desktop_hotkey_notes("windows", "F13", false).0,
            "global_shortcut_plugin"
        );
        assert_eq!(
            desktop_hotkey_notes("linux", "F13", false).0,
            "global_shortcut_plugin"
        );
        assert_eq!(
            desktop_hotkey_notes("linux", "F13", true).0,
            "linux_wayland_compositor_ctl_socket"
        );
    }

    #[test]
    fn focus_checks_need_the_matching_platform_proof() {
        let mut rows = crate::settings::first_run_permission_requirements();
        for os in ["windows", "linux"] {
            assert!(!focus_permission_proven(os, &[]));
            assert!(!focus_permission_proven(os, &rows));
        }
        let row = &mut rows[0];
        row.state = FirstRunPermissionState::Ready;
        row.id = "uia_focus".into();
        assert!(focus_permission_proven("windows", &rows));
        assert!(!focus_permission_proven("linux", &rows));
        rows[0].id = "accessibility_bus".into();
        assert!(focus_permission_proven("linux", &rows));
        assert!(!focus_permission_proven("windows", &rows));
    }

    #[test]
    fn scrub_sensitive_text_redacts_home_paths_and_emails() {
        let dirty = "Failed at /Users/alice/Library/Application_Support/io.kaydence.app/model.bin for user@example.org and C:\\Users\\bob\\AppData\\Local\\file.wav";
        let scrubbed = scrub_sensitive_text(dirty);
        assert!(!scrubbed.contains("alice"));
        assert!(!scrubbed.contains("bob"));
        assert!(!scrubbed.contains("user@example.org"));
        assert!(scrubbed.contains("<HOME>"));
        assert!(scrubbed.contains("<redacted-email>"));
    }

    #[test]
    fn redacted_diagnostics_bundle_contains_no_transcripts_or_paths() {
        let mut snapshot = AppSnapshot::default();
        snapshot.settings.first_run.hotkey_registration_error =
            Some("Failed near /home/secretuser/.config/hypr".to_string());
        let bundle = build_redacted_diagnostics_bundle(&snapshot, 2);

        assert_eq!(bundle.schema_version, DIAGNOSTICS_SCHEMA_VERSION);
        assert_eq!(bundle.audio_device_count, 2);
        assert!(bundle.ephemeral_wal);
        assert!(!bundle.json_payload.contains("secretuser"));
        assert!(bundle
            .recent_error_codes
            .contains(&"E_HOTKEY_UNREGISTERED".to_string()));

        let doctor = build_system_doctor_report(&snapshot, true);
        assert!(doctor.secure_input_active);
        assert!(doctor.notes.iter().all(|n| !n.contains("secretuser")));
    }
}
