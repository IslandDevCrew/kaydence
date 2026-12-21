import { useState } from "react";
import { UiIcon } from "../components/BrandMark";
import { AppCleanup } from "../components/AppCleanup";
import type {
  AppSnapshot,
  HistoryAudioAsset,
  HistorySession,
  HotkeyMode,
} from "../types/ipc";

function formatSessionTime(ms: number | null): string {
  if (ms === null) return "Saved";
  return new Intl.DateTimeFormat(undefined, {
    month: "short",
    day: "numeric",
    hour: "2-digit",
    minute: "2-digit",
  }).format(new Date(ms));
}

export interface HistorySettingsViewProps {
  activeAudio: HistoryAudioAsset | null;
  historyNote: string | null;
  sessions: HistorySession[];
  snapshot: AppSnapshot;
  onSelectModel: (modelId: string) => Promise<void>;
  onInstallLocalModel: (modelId: string) => Promise<void>;
  onChangeHotkeyBinding: (binding: string) => Promise<void>;
  onChangeHotkeyMode: (mode: HotkeyMode) => Promise<void>;
  onPlayAudio: (sessionId: string) => Promise<void>;
  onExportSession: (sessionId: string) => Promise<void>;
  onDeleteSession: (sessionId: string) => Promise<void>;
  onPurgeHistory: () => Promise<void>;
  onRefreshHistory: () => Promise<void>;
}

export function HistorySettingsView({
  activeAudio,
  historyNote,
  sessions,
  snapshot,
  onSelectModel,
  onInstallLocalModel,
  onChangeHotkeyBinding,
  onChangeHotkeyMode,
  onPlayAudio,
  onExportSession,
  onDeleteSession,
  onPurgeHistory,
  onRefreshHistory,
}: HistorySettingsViewProps): JSX.Element {
  const [confirmPurge, setConfirmPurge] = useState(false);
  const [showRaw, setShowRaw] = useState(false);

  const selectedModel =
    snapshot.settings.first_run.selected_asr_model_id ?? "whisper-base-en-q5_1";
  const candidates = snapshot.settings.first_run.asr_candidates;
  return (
    <div style={{ display: "flex", flexDirection: "column", gap: "12px" }}>
      <header className="kd-view-head">
        <div>
          <div className="kd-eyebrow">Local audio &amp; text</div>
          <h1>History &amp; Settings</h1>
          <p>
            Inspect local dictation sessions, verify ephemeral WAL audio cleanup, and select
            verified offline ASR models or hold-key bindings.
          </p>
        </div>
        <div style={{ display: "flex", gap: "6px", flexWrap: "wrap" }}>
          <button
            type="button"
            className="kd-btn"
            aria-pressed={showRaw}
            onClick={() => setShowRaw((v) => !v)}
          >
            {showRaw ? "Showing Raw ASR" : "Showing Cleaned Text"}
          </button>
          <button type="button" className="kd-btn" onClick={() => void onRefreshHistory()}>
            Refresh
          </button>
          <button
            type="button"
            className="kd-btn"
            style={{ color: "var(--danger-ink)" }}
            disabled={sessions.length === 0}
            aria-expanded={confirmPurge}
            onClick={() => setConfirmPurge(!confirmPurge)}
          >
            Purge All History
          </button>
        </div>
      </header>

      {confirmPurge && (
        <section className="kd-card" aria-label="Confirm history deletion">
          <p role="alert">Delete all local history, held text, saved session audio and history exports? This cannot be undone.</p>
          <div style={{ display: "flex", gap: "8px", marginTop: "12px" }}>
            <button type="button" className="kd-btn" onClick={() => setConfirmPurge(false)}>Cancel</button>
            <button type="button" className="kd-btn" style={{ color: "var(--danger-ink)" }}
              onClick={() => { setConfirmPurge(false); void onPurgeHistory(); }}>Delete everything listed</button>
          </div>
        </section>
      )}
      {historyNote ? (
        <div className="kd-card" role="status" style={{ fontSize: "var(--text-xs)" }}>
          {historyNote}
        </div>
      ) : null}

      <div className="kd-two-col">
        <section className="kd-card" aria-label="Local dictation history">
          <div className="kd-eyebrow" style={{ marginBottom: "6px" }}>
            Local History ({sessions.length} sessions · {snapshot.settings.privacy.history_retention_days}d retention)
          </div>

          {sessions.length === 0 ? (
            <p style={{ margin: 0, fontSize: "var(--text-xs)", color: "var(--muted)" }}>
              No local sessions retained on disk.
            </p>
          ) : (
            sessions.map((session) => {
              const isSecure = session.held_reason === "secure_field";
              const displayed = showRaw
                ? (session.raw_text ?? session.clean_text)
                : (session.clean_text ?? session.raw_text);
              return (
                <div
                  key={session.id}
                  style={{
                    padding: "9px 0",
                    borderTop: "1px solid var(--line)",
                    display: "flex",
                    flexDirection: "column",
                    gap: "5px",
                  }}
                >
                  <div
                    style={{
                      display: "flex",
                      justifyContent: "space-between",
                      alignItems: "center",
                      gap: "8px",
                      flexWrap: "wrap",
                    }}
                  >
                    <span className="kd-mono" style={{ fontSize: "var(--text-2xs)", color: "var(--muted)" }}>
                      {formatSessionTime(session.started_ms)} ·{" "}
                      <strong style={{ color: "var(--ink)" }}>
                        {session.target_app?.name ?? "Local target"}
                      </strong>
                    </span>
                    <span
                      className={
                        isSecure
                          ? "kd-badge kd-badge-shield"
                          : session.held_reason || session.failure || !session.injected_method
                            ? "kd-badge kd-badge-held"
                            : "kd-badge kd-badge-good"
                      }
                    >
                      {isSecure
                        ? "Refused · Secure Field"
                        : session.held_reason
                          ? `Held · ${session.held_reason}`
                          : session.failure ? "Incomplete" : session.injected_method ? `Sent · ${session.injected_method}` : "Recorded"}
                    </span>
                  </div>

                  {isSecure ? (
                    <div
                      style={{
                        fontSize: "var(--text-xs)",
                        color: "var(--shield-ink)",
                        display: "inline-flex",
                        alignItems: "center",
                        gap: "5px",
                      }}
                    >
                      <UiIcon name="lock" />
                      <span>Pre-persist SecureField guard blocked disk write.</span>
                    </div>
                  ) : (
                    <div style={{ fontSize: "var(--text-sm)" }}>
                      {displayed ?? "Session metadata only (ephemeral audio unlinked)."}
                    </div>
                  )}

                  {activeAudio?.sessionId === session.id ? (
                    <audio controls preload="metadata" style={{ width: "100%", height: "30px" }}>
                      <source src={activeAudio.src} type={activeAudio.mimeType} />
                    </audio>
                  ) : null}

                  <div style={{ display: "flex", gap: "6px", flexWrap: "wrap" }}>
                    {session.audio_path ? (
                      <button
                        type="button"
                        className="kd-btn"
                        style={{ minHeight: "24px" }}
                        onClick={() => void onPlayAudio(session.id)}
                      >
                        Play WAV
                      </button>
                    ) : null}
                    <button
                      type="button"
                      className="kd-btn"
                      style={{ minHeight: "24px" }}
                      onClick={() => void onExportSession(session.id)}
                    >
                      Export
                    </button>
                    <button
                      type="button"
                      className="kd-btn"
                      style={{ minHeight: "24px", color: "var(--danger-ink)" }}
                      onClick={() => void onDeleteSession(session.id)}
                    >
                      Delete
                    </button>
                  </div>
                </div>
              );
            })
          )}
        </section>

        <div className="kd-col">
          <AppCleanup sessions={sessions} />
          <section className="kd-card" aria-label="Engine and hotkey configuration">
            <div className="kd-eyebrow" style={{ marginBottom: "8px" }}>
              Local ASR Engine &amp; Hold Key
            </div>

            <div style={{ display: "flex", flexDirection: "column", gap: "9px" }}>
              <label style={{ display: "flex", flexDirection: "column", gap: "4px" }}>
                <span style={{ fontSize: "var(--text-xs)", fontWeight: 600 }}>
                  Offline speech model
                </span>
                <select
                  className="kd-select"
                  value={selectedModel}
                  onChange={(e) => void onSelectModel(e.target.value)}
                >
                  {candidates.map((c) => (
                    <option key={c.id} value={c.id}>
                      {c.id} ({c.size_mb} MB · {c.runtime})
                    </option>
                  ))}
                </select>
              </label>

              <button
                type="button"
                className="kd-btn"
                onClick={() => void onInstallLocalModel(selectedModel)}
              >
                Import local model…
              </button>

              <label style={{ display: "flex", flexDirection: "column", gap: "4px" }}>
                <span style={{ fontSize: "var(--text-xs)", fontWeight: 600 }}>
                  Global Dictation Key
                </span>
                <select
                  className="kd-select"
                  value={snapshot.settings.hotkey.primary_binding}
                  onChange={(e) => void onChangeHotkeyBinding(e.target.value)}
                >
                  {snapshot.settings.hotkey.primary_binding_options.map((opt) => (
                    <option key={opt.id} value={opt.id}>
                      {opt.label}
                    </option>
                  ))}
                </select>
              </label>

              <div>
                <span
                  style={{
                    display: "block",
                    fontSize: "var(--text-xs)",
                    fontWeight: 600,
                    marginBottom: "4px",
                  }}
                >
                  Trigger Mode
                </span>
                <div className="kd-mini-seg" style={{ gridTemplateColumns: "repeat(2, 1fr)" }}>
                  <button
                    type="button"
                    aria-pressed={snapshot.settings.hotkey.mode === "push_to_talk"}
                    onClick={() => void onChangeHotkeyMode("push_to_talk")}
                  >
                    Hold (Push-to-Talk)
                  </button>
                  <button
                    type="button"
                    aria-pressed={snapshot.settings.hotkey.mode === "toggle"}
                    onClick={() => void onChangeHotkeyMode("toggle")}
                  >
                    Press-to-Toggle
                  </button>
                </div>
              </div>
            </div>
          </section>

          <section className="kd-card" aria-label="Ephemeral WAL and privacy posture">
            <div className="kd-eyebrow" style={{ marginBottom: "6px" }}>
              Privacy &amp; recovery
            </div>
            <div className="kd-list-row">
              <span>Temporary audio</span>
              <span className="kd-badge kd-badge-good">{snapshot.settings.privacy.ephemeral_wal_enabled ? "Delete after sending" : "Retain locally"}</span>
            </div>
            <div className="kd-list-row">
              <span>Secure-Field Refusal</span>
              <span className="kd-badge kd-badge-shield">15s to keep text</span>
            </div>
            <div className="kd-list-row">
              <span>Opaque Focus Policy</span>
              <span className="kd-badge">
                {snapshot.settings.injection.unknown_focus_policy === "refuse"
                  ? "Fail-closed Refuse"
                  : "Warn & Allow"}
              </span>
            </div>
            <div className="kd-list-row">
              <span>Cloud Screen Capture</span>
              <span className="kd-badge kd-badge-good">Permanently Banned</span>
            </div>
          </section>
        </div>
      </div>
    </div>
  );
}
