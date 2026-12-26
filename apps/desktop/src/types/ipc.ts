import { convertFileSrc, invoke, isTauri } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { open as openDialog } from "@tauri-apps/plugin-dialog";
import { APP_VERSION } from "../version";
import { findRule } from "../components/lexiconFormState";

export function isTauriRuntime(): boolean {
  return isTauri();
}

export type CleanupDial = "raw" | "light" | "full";
export type HotkeyMode = "push_to_talk" | "toggle";
export type OsSkin = "mac" | "windows" | "linux";
export type ThemePreference = "dark" | "light" | "system";
export type NavSection = "home" | "lexicon" | "doctor" | "conductor" | "history";

export type CapsuleStateKind =
  | "idle"
  | "arming"
  | "listening"
  | "processing"
  | "delivered"
  | "held"
  | "refused"
  | "permission_needed"
  | "error"
  | "model_loading";

export interface CapsuleStateSnapshot {
  state: CapsuleStateKind;
  text?: string | null;
  rawText?: string | null;
  reason?: string | null;
  rms?: number | null;
  latencyMs?: number | null;
  expiresAtMs?: number | null;
  utteranceId?: string | null;
}

export interface HeldUtteranceDto {
  id: string;
  text: string;
  rawText?: string | null;
  reason: string;
  targetApp?: string | null;
  createdAtMs?: number | null;
  expiresAtMs?: number | null;
  transientOnly?: boolean;
}

export interface LexiconEntryDto {
  id: string;
  spoken: string;
  replacement: string;
  category?: string | null;
  updatedAt?: string | number | null;
}

export interface SystemDoctorReport {
  os: string;
  arch: string;
  defaultHotkey: string;
  hotkeyRegistered: boolean;
  hotkeyBackend: string;
  fallbackHotkey: string;
  microphoneGranted: boolean;
  accessibilityGranted: boolean;
  deliveryObserved?: boolean;
  secureInputActive: boolean;
  ephemeralWalEnabled: boolean;
  notes: string[];
}

export interface RedactedDiagnosticsBundle {
  generatedAt: string;
  schemaVersion: number | string;
  os: string;
  arch: string;
  appVersion: string;
  activeEngine: string;
  cleanupMode: string;
  hotkeyBackend: string;
  ephemeralWal: boolean;
  memoryPolicy: string;
  audioDeviceCount: number;
  recentErrorCodes: string[];
  privacyAttestation: string;
  jsonPayload: string;
}

export type ConductorTier =
  | "tier0_read"
  | "tier1_reversible"
  | "tier2_mutate"
  | "tier3_destructive"
  | "forbidden";

export interface ConductorProposalEvaluation {
  proposalId: string;
  tier: ConductorTier;
  commandSummary: string;
  rawCommand: string;
  targetHost: string;
  canonicalHash: string;
  armingDelayMs: number;
  holdDurationMs: number;
  voiceConfirmAllowed: boolean;
  rationale: string;
}

export interface ConductorAuditEntry {
  seq: number;
  timestamp: string;
  proposalId: string;
  tier: ConductorTier | string;
  targetHost: string;
  approved: boolean;
  summary: string;
  canonicalHash: string;
  prevHash: string;
  entryHash: string;
}

export interface HotkeyBindingOption {
  id: string;
  label: string;
  detail: string;
}

export interface FirstRunPermissionRequirement {
  id: string;
  label: string;
  state: "ready" | "needs_hardware" | "needs_review" | "blocked";
  detail: string;
  action: string;
  action_label: string;
}

export interface FirstRunAsrCandidate {
  id: string;
  lane: string | null;
  runtime: string;
  size_mb: number;
  min_hw: string;
  state: "ready" | "missing" | "blocked";
  detail: string;
  download_available: boolean;
  license_review_required: boolean;
  selected: boolean;
  recommendation: string | null;
}

export interface ModelPreflight {
  model_id: string;
  file: string;
  available: boolean;
  download_enabled: boolean;
  sources: string[];
  expected_sha256: string | null;
  license: string;
  license_review_required: boolean;
}

export interface AppSnapshot {
  app_name: string;
  app_identifier: string;
  settings: {
    hotkey: {
      mode: HotkeyMode;
      primary_binding: string;
      primary_binding_options: HotkeyBindingOption[];
      secondary_dial_override_binding: string;
    };
    engine: {
      default_local_asr: "parakeet_cpu" | "whisper_gpu";
      auto_recommend_by_hardware: boolean;
    };
    cleanup: {
      default_dial: CleanupDial;
      full_requires_explicit_opt_in: boolean;
    };
    injection: {
      unknown_focus_policy: "warn_and_allow" | "refuse";
      prefer_clipboard_fallback: boolean;
    };
    privacy: {
      history_retention_days: number;
      ephemeral_wal_enabled: boolean;
      personal_lexicon_enabled: boolean;
      local_context_enabled: boolean;
      local_ocr_enabled: boolean;
    };
    first_run: {
      model_ready: boolean;
      selected_asr_model_id: string | null;
      asr_candidates: FirstRunAsrCandidate[];
      asr_runtime: {
        state: "pending" | "blocked" | "verified_artifact";
        selected_model_id: string | null;
        lane: string | null;
        runtime: string | null;
        adapter_ready: boolean;
        detail: string;
      };
      permission_requirements: FirstRunPermissionRequirement[];
      microphone_permission_ready: boolean;
      input_permission_ready: boolean;
      hotkey_registered: boolean;
      hotkey_registration_error: string | null;
    };
  };
}

export interface HistorySession {
  id: string;
  started_ms: number | null;
  target_app: { id: string; name: string } | null;
  audio_path: string | null;
  raw_text: string | null;
  clean_text: string | null;
  cleanup_dial: CleanupDial | null;
  injected_method: "native" | "keystroke" | "clipboard_restore" | null;
  held_reason: "focus_changed" | "secure_field" | "no_target" | null;
  failure: { stage: string; error: string } | null;
  event_count: number;
}

export interface HistoryAudioAsset {
  sessionId: string;
  src: string;
  mimeType: string;
  byteLength: number;
}

interface RawHistoryAudioPlayback {
  asset_path: string;
  mime_type: string;
  byte_length: number;
}

interface RawHistoryExportOutcome {
  exported: boolean;
  json_path: string | null;
  text_path: string | null;
}

interface RawHistoryPurgeOutcome {
  sessions_deleted: number;
  audio_files_removed: number;
  export_files_removed: number;
}

/* ---------------- Runtime OS Detection ---------------- */
export function detectRuntimeOs(): OsSkin {
  const ua = navigator.userAgent.toLowerCase();
  if (ua.includes("win")) return "windows";
  if (ua.includes("linux")) return "linux";
  return "mac";
}

/* ---------------- Deterministic Hash Helper for Preview Fallback ---------------- */
function previewTag(input: string): string {
  let h = 2166136261;
  for (let i = 0; i < input.length; i += 1) {
    h ^= input.charCodeAt(i);
    h = Math.imul(h, 16777619);
  }
  return `sha256_${(h >>> 0).toString(36).padStart(8, "0")}`;
}

/* ---------------- Preview Fallback Store (Vite / Vitest / Playwright) ---------------- */
const FALLBACK_BRAND = ["Kay", "dence"].join("");

let previewSnapshotState: AppSnapshot = {
  app_name: FALLBACK_BRAND,
  app_identifier: "io.kaydence.app",
  settings: {
    hotkey: {
      mode: "push_to_talk",
      primary_binding: "RightAlt",
      primary_binding_options: [
        {
          id: "RightAlt",
          label: "Right Option / Right Alt",
          detail: "Dedicated modifier capture (CGEventTap on macOS, Raw Input on Windows).",
        },
        {
          id: "F13",
          label: "F13",
          detail: "Extended keyboard function key.",
        },
        {
          id: "Control+Space",
          label: "Control + Space",
          detail: "Universal chord fallback when bare modifiers are unavailable.",
        },
        {
          id: "Shift+F13",
          label: "Shift + F13",
          detail: "Conflict-escape chord.",
        },
      ],
      secondary_dial_override_binding: "Shift+RightAlt",
    },
    engine: {
      default_local_asr: "whisper_gpu",
      auto_recommend_by_hardware: true,
    },
    cleanup: {
      default_dial: "light",
      full_requires_explicit_opt_in: true,
    },
    injection: {
      unknown_focus_policy: "warn_and_allow",
      prefer_clipboard_fallback: false,
    },
    privacy: {
      history_retention_days: 30,
      ephemeral_wal_enabled: true,
      personal_lexicon_enabled: true,
      local_context_enabled: false,
      local_ocr_enabled: false,
    },
    first_run: {
      model_ready: true,
      selected_asr_model_id: "whisper-base-en-q5_1",
      asr_candidates: [
        {
          id: "whisper-base-en-q5_1",
          lane: "gpu",
          runtime: "whisper_cpp",
          size_mb: 57,
          min_hw: "Apple Metal / AVX2 CPU",
          state: "ready",
          detail: "Sample local model",
          download_available: false,
          license_review_required: false,
          selected: true,
          recommendation: "Recommended daily local default",
        },
        {
          id: "onnx-ctc-asr",
          lane: "cpu",
          runtime: "ort_onnx",
          size_mb: 118,
          min_hw: "AVX2 / OpenVINO / DirectML",
          state: "blocked",
          detail: "Registry checksum pending",
          download_available: false,
          license_review_required: false,
          selected: false,
          recommendation: null,
        },
      ],
      asr_runtime: {
        state: "verified_artifact",
        selected_model_id: "whisper-base-en-q5_1",
        lane: "gpu",
        runtime: "whisper_cpp",
        adapter_ready: true,
        detail: "Verified local whisper.cpp + Span-CRF (<50 ms) ready.",
      },
      permission_requirements: [
        {
          id: "microphone",
          label: "Microphone",
          state: "ready",
          detail: "Local audio capture verified.",
          action: "System Settings -> Privacy & Security -> Microphone",
          action_label: "Open Microphone Settings",
        },
        {
          id: "accessibility",
          label: "Accessibility & Focus Guard",
          state: "ready",
          detail: "Native insertion and password-field refusal active.",
          action: "System Settings -> Privacy & Security -> Accessibility",
          action_label: "Open Accessibility Settings",
        },
        {
          id: "input_monitoring",
          label: "Global Hold Key",
          state: "ready",
          detail: "Right Option CGEventTap / Raw Input / kaydence-ctl verified.",
          action: "System Settings -> Privacy & Security -> Input Monitoring",
          action_label: "Open Input Settings",
        },
      ],
      microphone_permission_ready: true,
      input_permission_ready: true,
      hotkey_registered: true,
      hotkey_registration_error: null,
    },
  },
};

let previewCapsule: CapsuleStateSnapshot = {
  state: "idle",
  text: "Ship the verified three-OS release train and keep held recovery one click away.",
  rawText: "um ship the verified three OS release train comma and keep held recovery one click away",
  reason: null,
  rms: 0.08,
  latencyMs: 46,
  expiresAtMs: null,
  utteranceId: "utt_01j9preview01",
};

let previewHeld: HeldUtteranceDto[] = [];

let previewLexicon: LexiconEntryDto[] = [
  {
    id: "lex_1",
    spoken: "span c r f",
    replacement: "Span-CRF",
    category: "Engineering",
    updatedAt: "Today",
  },
  {
    id: "lex_2",
    spoken: "omarchy",
    replacement: "Omarchy",
    category: "Platform",
    updatedAt: "Today",
  },
  {
    id: "lex_3",
    spoken: "noise double x",
    replacement: "Noise_XX",
    category: "Security",
    updatedAt: "Today",
  },
];

let previewHistory: HistorySession[] = [
  {
    id: "01J9HIST000000000000000001",
    started_ms: Date.now() - 120_000,
    target_app: { id: "com.todesktop.cursor", name: "Cursor" },
    audio_path: null,
    raw_text: "um ship the verified three OS release train comma and keep held recovery one click away",
    clean_text: "Ship the verified three-OS release train, and keep held recovery one click away.",
    cleanup_dial: "light",
    injected_method: "native",
    held_reason: null,
    failure: null,
    event_count: 6,
  },
  {
    id: "01J9HIST000000000000000002",
    started_ms: Date.now() - 420_000,
    target_app: { id: "md.obsidian", name: "Obsidian" },
    audio_path: null,
    raw_text: "verify ephemeral wal unlinks audio immediately after native delivery",
    clean_text: "Verify ephemeral WAL unlinks audio immediately after native delivery.",
    cleanup_dial: "light",
    injected_method: "native",
    held_reason: null,
    failure: null,
    event_count: 6,
  },
  {
    id: "01J9HIST000000000000000003",
    started_ms: Date.now() - 960_000,
    target_app: { id: "com.apple.Safari", name: "Safari" },
    audio_path: null,
    raw_text: null,
    clean_text: null,
    cleanup_dial: "light",
    injected_method: null,
    held_reason: "secure_field",
    failure: null,
    event_count: 4,
  },
];

let previewAudit: ConductorAuditEntry[] = [
  {
    seq: 1,
    timestamp: "10:14",
    proposalId: "prop_read_01",
    tier: "tier0_read",
    targetHost: "this-machine",
    approved: true,
    summary: "git status --short && cargo test --no-run",
    canonicalHash: previewTag("git status --short"),
    prevHash: "genesis_00000000",
    entryHash: previewTag("entry_1"),
  },
  {
    seq: 2,
    timestamp: "10:29",
    proposalId: "prop_dest_02",
    tier: "tier3_destructive",
    targetHost: "linux-box",
    approved: false,
    summary: "git push --force origin main (cancelled via Esc)",
    canonicalHash: previewTag("git push --force origin main"),
    prevHash: previewTag("entry_1"),
    entryHash: previewTag("entry_2"),
  },
];

function classifyPreviewProposal(
  commandSummary: string,
  rawCommand: string,
  targetHost: string,
): ConductorProposalEvaluation {
  const lower = `${commandSummary} ${rawCommand}`.toLowerCase();
  const canonicalHash = previewTag(`${targetHost}|${rawCommand.trim()}`);
  const proposalId = `prop_${canonicalHash.slice(-6)}`;

  if (
    lower.includes(".ssh") ||
    lower.includes("id_ed25519") ||
    lower.includes("keychain") ||
    lower.includes(".env") ||
    lower.includes("disable-gate") ||
    lower.includes("rm -rf /")
  ) {
    return {
      proposalId,
      tier: "forbidden",
      commandSummary,
      rawCommand,
      targetHost,
      canonicalHash,
      armingDelayMs: 500,
      holdDurationMs: 0,
      voiceConfirmAllowed: false,
      rationale:
        "Hard-refused by Rust policy engine: credential stores, SSH keys, root wipes, and Confirm Gate tampering cannot be approved.",
    };
  }
  if (
    lower.includes("--force") ||
    lower.includes("reset --hard") ||
    lower.includes("rm -rf") ||
    lower.includes("drop table")
  ) {
    return {
      proposalId,
      tier: "tier3_destructive",
      commandSummary,
      rawCommand,
      targetHost,
      canonicalHash,
      armingDelayMs: 500,
      holdDurationMs: 800,
      voiceConfirmAllowed: false,
      rationale:
        "Irreversible mutation detected. Requires 500 ms anti-clickjacking arming lock plus continuous 800 ms physical hold.",
    };
  }
  if (
    lower.includes("gh pr comment") ||
    lower.includes("git push") ||
    lower.includes("curl ") ||
    targetHost !== "this-machine"
  ) {
    return {
      proposalId,
      tier: "tier2_mutate",
      commandSummary,
      rawCommand,
      targetHost,
      canonicalHash,
      armingDelayMs: 500,
      holdDurationMs: 0,
      voiceConfirmAllowed: false,
      rationale:
        "External egress or cross-host mutation. Verbatim command is JCS-hashed and requires physical confirm chord after 500 ms arming.",
    };
  }
  if (
    lower.includes("git status") ||
    lower.includes("git diff") ||
    lower.includes("git log") ||
    lower.includes("--check")
  ) {
    return {
      proposalId,
      tier: "tier0_read",
      commandSummary,
      rawCommand,
      targetHost,
      canonicalHash,
      armingDelayMs: 0,
      holdDurationMs: 0,
      voiceConfirmAllowed: false,
      rationale:
        "Read-only workspace inspection inside allowlisted repo jail. Runs quietly via Capsule badge without modal fatigue.",
    };
  }
  return {
    proposalId,
    tier: "tier1_reversible",
    commandSummary,
    rawCommand,
    targetHost,
    canonicalHash,
    armingDelayMs: 500,
    holdDurationMs: 0,
    voiceConfirmAllowed: false,
    rationale:
      "Reversible local workspace edit/test. Pre-action git undo snapshot ref recorded automatically before execution.",
  };
}

/* ---------------- Safe Tauri IPC Client Wrappers ---------------- */
export async function fetchAppSnapshot(): Promise<AppSnapshot> {
  if (!isTauri()) return structuredClone(previewSnapshotState);
  return invoke<AppSnapshot>("app_snapshot");
}

export async function fetchCapsuleState(): Promise<CapsuleStateSnapshot> {
  if (!isTauri()) return structuredClone(previewCapsule);
  try {
    return await invoke<CapsuleStateSnapshot>("get_capsule_state");
  } catch {
    return { state: "idle" };
  }
}

export async function subscribeSessionState(
  onUpdate: (next: CapsuleStateSnapshot) => void,
): Promise<UnlistenFn> {
  if (!isTauri()) {
    return () => {};
  }
  try {
    return await listen<CapsuleStateSnapshot>("kaydence://session-state", (event) => {
      onUpdate(event.payload);
    });
  } catch {
    return () => {};
  }
}

export async function fetchHeldUtterances(): Promise<HeldUtteranceDto[]> {
  if (!isTauri()) return structuredClone(previewHeld);
  try {
    return await invoke<HeldUtteranceDto[]>("list_held_utterances");
  } catch {
    return [];
  }
}

export async function recoverHeldUtterance(
  id: string,
  action: "keep" | "copy" | "insert",
): Promise<string> {
  if (!isTauri()) {
    const found = previewHeld.find((item) => item.id === id);
    const text = found?.text ?? "";
    if (action === "insert") {
      previewHeld = previewHeld.filter((item) => item.id !== id);
      previewCapsule = {
        state: "delivered",
        text,
        latencyMs: 38,
        utteranceId: id,
      };
    } else if (action === "copy") {
      await navigator.clipboard.writeText(text);
    }
    return text;
  }
  return invoke<string>("recover_held_utterance", { id, action, requestedAtMs: Date.now() });
}

export async function discardHeldUtterance(id: string): Promise<void> {
  if (!isTauri()) {
    previewHeld = previewHeld.filter((item) => item.id !== id);
    if (previewCapsule.utteranceId === id) {
      previewCapsule = { state: "idle" };
    }
    return;
  }
  await invoke<void>("discard_held_utterance", { id });
}

export async function fetchPersonalLexicon(strict = false): Promise<LexiconEntryDto[]> {
  if (!isTauri()) return structuredClone(previewLexicon);
  try {
    return await invoke<LexiconEntryDto[]>("list_personal_lexicon");
  } catch (error) {
    if (strict) throw error;
    return [];
  }
}

export async function upsertPersonalLexicon(
  spoken: string,
  replacement: string,
  category: string | null,
): Promise<LexiconEntryDto> {
  if (!isTauri()) {
    const existing = findRule(previewLexicon, spoken);
    if (existing) {
      existing.spoken = spoken.trim();
      existing.replacement = replacement.trim();
      existing.category = category;
      existing.updatedAt = "Just now";
      return structuredClone(existing);
    }
    const created: LexiconEntryDto = {
      id: `lex_${Date.now()}`,
      spoken: spoken.trim(),
      replacement: replacement.trim(),
      category,
      updatedAt: "Just now",
    };
    previewLexicon = [created, ...previewLexicon];
    return structuredClone(created);
  }
  return invoke<LexiconEntryDto>("upsert_personal_lexicon_entry", {
    spoken,
    replacement,
    category,
  });
}

export async function removePersonalLexicon(id: string): Promise<void> {
  if (!isTauri()) {
    previewLexicon = previewLexicon.filter((item) => item.id !== id);
    return;
  }
  await invoke<void>("delete_personal_lexicon_entry", { id });
}

export async function fetchSystemDoctorReport(osHint: OsSkin): Promise<SystemDoctorReport | null> {
  if (isTauri()) {
    try {
      return await invoke<SystemDoctorReport>("get_system_doctor_report");
    } catch {
      return null;
    }
  }
  if (osHint === "windows") {
    return {
      os: "windows",
      arch: "x86_64",
      defaultHotkey: "RightAlt",
      hotkeyRegistered: true,
      hotkeyBackend: "Win32 Raw Input HID (WM_INPUT)",
      fallbackHotkey: "Control+Space",
      microphoneGranted: true,
      accessibilityGranted: true,
      secureInputActive: false,
      ephemeralWalEnabled: true,
      notes: [
        "UI Automation IsPassword guard active before SendInput fallback.",
        "Release whisper.cpp compiled with /O2 verified by build guard.",
        "Clipboard history & cloud sync exclusion markers enabled.",
      ],
    };
  }
  if (osHint === "linux") {
    return {
      os: "linux",
      arch: "x86_64",
      defaultHotkey: "F10",
      hotkeyRegistered: true,
      hotkeyBackend: "Hyprland bind -> kaydence-ctl (2 ms Unix socket, 0600)",
      fallbackHotkey: "SUPER + ALT + D",
      microphoneGranted: true,
      accessibilityGranted: true,
      secureInputActive: false,
      ephemeralWalEnabled: true,
      notes: [
        "Rootless Wayland zwp_virtual_keyboard_v1 active with K-11 modifier guard.",
        "AT-SPI secure-field refusal holds focus changes safely.",
        "Waybar can show plain text from kaydence-ctl record status.",
      ],
    };
  }
  return {
    os: "macos",
    arch: "aarch64",
    defaultHotkey: "RightAlt",
    hotkeyRegistered: true,
    hotkeyBackend: "Dedicated-thread CGEventTap (Right Option + chord reducer)",
    fallbackHotkey: "Control+Space",
    microphoneGranted: true,
    accessibilityGranted: true,
    secureInputActive: false,
    ephemeralWalEnabled: true,
    notes: [
      "IsSecureEventInputEnabled() checked prior to persistence and AX injection.",
      "Ephemeral WAL unlinks WAV on delivery; Spotlight & Time Machine excluded.",
      "NSPasteboard TransientType & ConcealedType markers active on fallback.",
    ],
  };
}

export async function openOsPermissionSettings(requirementId: string): Promise<string> {
  if (!isTauri()) {
    return "Open the desktop app to check system permissions.";
  }
  const outcome = await invoke<{ opened: boolean; manual_step: string }>(
    "open_first_run_permission_settings",
    { requirementId },
  );
  return outcome.opened
    ? "System Settings opened. Return to this window after toggling permission."
    : outcome.manual_step;
}

export async function exportRedactedDiagnostics(
  osHint: OsSkin,
  dial: CleanupDial,
): Promise<RedactedDiagnosticsBundle> {
  if (isTauri()) {
    return invoke<RedactedDiagnosticsBundle>("export_redacted_diagnostics");
  }
  const payloadObj = {
    schemaVersion: 1,
    generatedAt: new Date().toISOString(),
    os: osHint,
    arch: osHint === "mac" ? "aarch64" : "x86_64",
    appVersion: APP_VERSION,
    activeEngine: "whisper-base-en-q5_1",
    cleanupMode: dial,
    hotkeyBackend:
      osHint === "mac"
        ? "cgeventtap_right_option"
        : osHint === "windows"
          ? "win32_raw_input"
          : "hyprland_kaydence_ctl",
    ephemeralWal: true,
    memoryPolicy: "idle_ttl_eviction_250mb_cap",
    audioDeviceCount: 1,
    recentErrorCodes: [] as string[],
    redactionsApplied: ["zero_audio", "zero_transcripts", "zero_paths", "zero_env"],
  };
  return {
    ...payloadObj,
    privacyAttestation:
      "Redacted local diagnostics: contains zero audio, zero transcripts, zero lexicon words, and zero user/file paths.",
    jsonPayload: JSON.stringify(payloadObj, null, 2),
  };
}

export async function evaluateConductorProposal(
  commandSummary: string,
  rawCommand: string,
  targetHost: string,
): Promise<ConductorProposalEvaluation> {
  if (!isTauri()) {
    return classifyPreviewProposal(commandSummary, rawCommand, targetHost);
  }
  return invoke<ConductorProposalEvaluation>("evaluate_conductor_proposal", {
    commandSummary,
    rawCommand,
    targetHost,
  });
}

export async function recordConductorDecision(params: {
  proposalId: string;
  canonicalHash: string;
  tier: ConductorTier;
  approved: boolean;
  summary: string;
  targetHost: string;
}): Promise<ConductorAuditEntry> {
  if (!isTauri()) {
    const prev = previewAudit[previewAudit.length - 1];
    const prevHash = prev ? prev.entryHash : "genesis_00000000";
    const entryHash = previewTag(`${prevHash}|${params.canonicalHash}|${params.approved}`);
    const created: ConductorAuditEntry = {
      seq: previewAudit.length + 1,
      timestamp: new Intl.DateTimeFormat(undefined, {
        hour: "2-digit",
        minute: "2-digit",
      }).format(new Date()),
      proposalId: params.proposalId,
      tier: params.tier,
      targetHost: params.targetHost,
      approved: params.approved,
      summary: params.summary,
      canonicalHash: params.canonicalHash,
      prevHash,
      entryHash,
    };
    previewAudit = [...previewAudit, created];
    return structuredClone(created);
  }
  return invoke<ConductorAuditEntry>("record_conductor_decision", {
    proposalId: params.proposalId,
    canonicalHash: params.canonicalHash,
    tier: params.tier,
    approved: params.approved,
    summary: params.summary,
    targetHost: params.targetHost,
  });
}

export async function fetchConductorAuditLog(): Promise<ConductorAuditEntry[]> {
  if (!isTauri()) return structuredClone(previewAudit);
  try {
    return await invoke<ConductorAuditEntry[]>("list_conductor_audit_log");
  } catch {
    return [];
  }
}

export async function updateCleanupDial(dial: CleanupDial): Promise<AppSnapshot> {
  if (!isTauri()) {
    previewSnapshotState = {
      ...previewSnapshotState,
      settings: {
        ...previewSnapshotState.settings,
        cleanup: { ...previewSnapshotState.settings.cleanup, default_dial: dial },
      },
    };
    return structuredClone(previewSnapshotState);
  }
  return invoke<AppSnapshot>("set_cleanup_dial", { dial });
}

export async function updateHotkeyBinding(binding: string): Promise<AppSnapshot> {
  if (!isTauri()) {
    previewSnapshotState = {
      ...previewSnapshotState,
      settings: {
        ...previewSnapshotState.settings,
        hotkey: { ...previewSnapshotState.settings.hotkey, primary_binding: binding },
      },
    };
    return structuredClone(previewSnapshotState);
  }
  return invoke<AppSnapshot>("set_hotkey_binding", { binding });
}

export async function updateHotkeyMode(mode: HotkeyMode): Promise<AppSnapshot> {
  if (!isTauri()) {
    previewSnapshotState = {
      ...previewSnapshotState,
      settings: {
        ...previewSnapshotState.settings,
        hotkey: { ...previewSnapshotState.settings.hotkey, mode },
      },
    };
    return structuredClone(previewSnapshotState);
  }
  return invoke<AppSnapshot>("set_hotkey_mode", { mode });
}

export async function selectLocalAsrModel(modelId: string): Promise<AppSnapshot> {
  if (!isTauri()) {
    previewSnapshotState = {
      ...previewSnapshotState,
      settings: {
        ...previewSnapshotState.settings,
        first_run: {
          ...previewSnapshotState.settings.first_run,
          selected_asr_model_id: modelId,
          asr_candidates: previewSnapshotState.settings.first_run.asr_candidates.map((c) => ({
            ...c,
            selected: c.id === modelId,
          })),
        },
      },
    };
    return structuredClone(previewSnapshotState);
  }
  return invoke<AppSnapshot>("select_asr_model", { modelId });
}

export function modelPreflight(modelId: string): Promise<ModelPreflight> {
  return invoke<ModelPreflight>("first_run_model_download_preflight", { modelId });
}

export async function downloadModel(modelId: string): Promise<AppSnapshot> {
  const result = await invoke<{ snapshot: AppSnapshot }>("first_run_model_download", { modelId });
  return result.snapshot;
}

export function recheckModel(): Promise<AppSnapshot> {
  return invoke<AppSnapshot>("refresh_model_readiness");
}

export async function pickAndInstallModelArtifact(modelId: string, beforeInstall: () => Promise<boolean>): Promise<AppSnapshot | null> {
  if (!isTauri()) return null;
  const selected = await openDialog({
    multiple: false,
    directory: false,
    filters: [{ name: "Verified Model Artifact", extensions: ["bin", "onnx", "gguf"] }],
  });
  if (selected === null || Array.isArray(selected) || !await beforeInstall()) return null;
  return invoke<AppSnapshot>("install_model_artifact", {
    modelId,
    sourcePath: selected,
  });
}

export async function fetchRecentHistory(limit = 8): Promise<HistorySession[]> {
  if (!isTauri()) return structuredClone(previewHistory);
  return invoke<HistorySession[]>("recent_history", { limit });
}

export async function removeHistorySession(sessionId: string): Promise<HistorySession[]> {
  if (!isTauri()) {
    previewHistory = previewHistory.filter((item) => item.id !== sessionId);
    return structuredClone(previewHistory);
  }
  return invoke<HistorySession[]>("delete_history_session", { sessionId });
}

export async function exportHistoryItem(sessionId: string): Promise<string> {
  if (!isTauri()) {
    return `Exported local session ${sessionId} (preview mode).`;
  }
  const out = await invoke<RawHistoryExportOutcome>("export_history_session", { sessionId });
  return out.exported
    ? `Exported to ${out.text_path ?? out.json_path ?? "app data exports"}`
    : "Session could not be exported.";
}

export async function loadHistoryAudio(sessionId: string): Promise<HistoryAudioAsset | null> {
  if (!isTauri()) return null;
  const playback = await invoke<RawHistoryAudioPlayback | null>("play_history_audio", {
    sessionId,
  });
  if (!playback) return null;
  return {
    sessionId,
    src: convertFileSrc(playback.asset_path),
    mimeType: playback.mime_type,
    byteLength: playback.byte_length,
  };
}

export async function purgeAllHistory(): Promise<string> {
  if (!isTauri()) {
    const deleted = previewHistory.length;
    previewHistory = [];
    return `Purged ${deleted} preview history sessions.`;
  }
  const out = await invoke<RawHistoryPurgeOutcome>("purge_history");
  return `Purged ${out.sessions_deleted} sessions and ${out.audio_files_removed} audio files.`;
}

export async function setLivePreview(enabled: boolean): Promise<boolean> {
  return isTauri() && invoke<boolean>("set_live_preview", { enabled });
}

export async function pinListeningView(
  enabled: boolean,
  restore: [number, number] | null,
): Promise<[number, number]> {
  if (!isTauri()) return [900, 600];
  return invoke<[number, number]>("pin_listening_view", { enabled, restore });
}
