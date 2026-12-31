import { useState, type ReactNode } from "react";
import { UiIcon } from "../components/BrandMark";
import { AppCleanup } from "../components/AppCleanup";
import type {
  AppSnapshot,
  FocusPolicy,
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
  modelSetup: ReactNode;
  compositorShortcut: boolean;
  activeShortcut: string;
  optionFallback: boolean;
  settingsBusy: boolean;
  onChangeFocusPolicy: (policy: FocusPolicy) => Promise<void>;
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
  modelSetup,
  compositorShortcut,
  activeShortcut,
  optionFallback,
  settingsBusy,
  onChangeFocusPolicy,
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
  const [copyStatus, setCopyStatus] = useState("");

  return (
    <div style={{ display: "flex", flexDirection: "column", gap: "12px" }}>
      <header className="kd-view-head">
        <div>
          <div className="kd-eyebrow">Local audio &amp; text</div>
          <h1>History &amp; Settings</h1>
          <p>
            Review recent dictations and choose your local speech model and shortcut.
          </p>
        </div>
        <div style={{ display: "flex", gap: "6px", flexWrap: "wrap" }}>
          <button
            type="button"
            className="kd-btn"
            aria-pressed={showRaw}
            onClick={() => setShowRaw((v) => !v)}
          >
            {showRaw ? "Show cleaned text" : "Show original words"}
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
            Clear history
          </button>
        </div>
      </header>

      {modelSetup}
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
          {copyStatus && <p className="ls-quiet" role="status">{copyStatus}</p>}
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
              const concealed = Boolean(session.held_reason);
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

                  {concealed ? (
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
                      <span>{isSecure ? "Text hidden for this protected field." : "Draft hidden. Open Review held to see it."}</span>
                    </div>
                  ) : (
                    <div style={{ fontSize: "var(--text-sm)", overflowWrap: "anywhere", whiteSpace: "pre-wrap" }}>
                      {displayed ?? "No transcript available."}
                    </div>
                  )}
                  {session.failure?.stage === "inject" && !isSecure &&
                    <span className="ls-quiet">Check the destination before reusing this text. Some words may already be there.</span>}

                  {!concealed && activeAudio?.sessionId === session.id ? (
                    <audio controls preload="metadata" style={{ width: "100%", height: "30px" }}>
                      <source src={activeAudio.src} type={activeAudio.mimeType} />
                    </audio>
                  ) : null}

                  <div style={{ display: "flex", gap: "6px", flexWrap: "wrap" }}>
                    {!concealed && displayed && <button type="button" className="kd-btn"
                      style={{ minHeight: "24px" }}
                      onClick={async () => {
                        try { await navigator.clipboard.writeText(displayed); setCopyStatus("Copied the displayed text."); }
                        catch { setCopyStatus("Couldn’t copy. Select the text and use your usual copy shortcut."); }
                        window.setTimeout(() => setCopyStatus(""), 2500);
                      }}>Copy text</button>}
                    {!concealed && session.audio_path ? (
                      <button
                        type="button"
                        className="kd-btn"
                        style={{ minHeight: "24px" }}
                        onClick={() => void onPlayAudio(session.id)}
                      >
                        Play WAV
                      </button>
                    ) : null}
                    {!concealed && <button
                      type="button"
                      className="kd-btn"
                      style={{ minHeight: "24px" }}
                      onClick={() => void onExportSession(session.id)}
                    >
                      Export
                    </button>}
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
          <section className="kd-card" aria-label="Hotkey configuration">
            <div className="kd-eyebrow" style={{ marginBottom: "8px" }}>
              Dictation shortcut
            </div>

            {compositorShortcut ? (
              <p>Wayland uses the keys set in your desktop. Open System Doctor for the Hyprland bindings or set a shortcut to <code>kaydence-ctl record toggle</code>.</p>
            ) : <div style={{ display: "flex", flexDirection: "column", gap: "9px" }}>
              <label style={{ display: "flex", flexDirection: "column", gap: "4px" }}>
                <span style={{ fontSize: "var(--text-xs)", fontWeight: 600 }}>
                  Preferred shortcut
                </span>
                <select
                  className="kd-select"
                  value={snapshot.settings.hotkey.primary_binding}
                  disabled={settingsBusy}
                  onChange={(e) => void onChangeHotkeyBinding(e.target.value)}
                >
                  {snapshot.settings.hotkey.primary_binding_options.map((opt) => (
                    <option key={opt.id} value={opt.id}>
                      {opt.label}
                    </option>
                  ))}
                </select>
              </label>
              <p className="ls-quiet">
                {activeShortcut === "Check shortcut" ? "Check the shortcut in System Doctor." : <>Active now · <b>{activeShortcut}</b></>}
                {optionFallback && " Allow Accessibility in System Settings, then quit and reopen the app to try Right Option."}
              </p>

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
                    disabled={settingsBusy}
                    onClick={() => void onChangeHotkeyMode("push_to_talk")}
                  >
                    Hold (Push-to-Talk)
                  </button>
                  <button
                    type="button"
                    aria-pressed={snapshot.settings.hotkey.mode === "toggle"}
                    disabled={settingsBusy}
                    onClick={() => void onChangeHotkeyMode("toggle")}
                  >
                    Press-to-Toggle
                  </button>
                </div>
              </div>
            </div>}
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
              <span>Protected text</span>
              <span className="kd-badge kd-badge-shield">15s to keep text</span>
            </div>
            <div className="kd-list-row">
              <label htmlFor="unknown-field">When a field can’t be verified</label>
              <select className="kd-select" id="unknown-field" aria-describedby="field-policy-help"
                disabled={settingsBusy}
                value={snapshot.settings.injection.unknown_focus_policy}
                onChange={e => void onChangeFocusPolicy(e.currentTarget.value === "refuse" ? "refuse" : "warn_and_allow")}>
                <option value="warn_and_allow">Send with a warning</option>
                <option value="refuse">Block insertion</option>
              </select>
              <p id="field-policy-help">This applies only inside the original window. Known password fields always block insertion.</p>
            </div>
            <div className="kd-list-row">
              <span>Screen capture</span>
              <span className="kd-badge kd-badge-good">Off</span>
            </div>
          </section>
        </div>
      </div>
    </div>
  );
}
