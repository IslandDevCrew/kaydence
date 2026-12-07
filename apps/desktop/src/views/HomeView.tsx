import { useState } from "react";
import { UiIcon } from "../components/BrandMark";
import type {
  CleanupDial,
  HeldUtteranceDto,
  HistorySession,
  NavSection,
  OsSkin,
  SystemDoctorReport,
} from "../types/ipc";

const DIAL_DESCRIPTIONS: Record<CleanupDial, string> = {
  raw: "Verbatim ASR tokens · 0 ms cleanup overhead.",
  light: "Span-CRF token tagger (<50 ms CPU) · drops fillers & repairs, 0 hallucinations.",
  full: "Explicit opt-in local rewrite · never alters words silently.",
};

function formatTime(startedMs: number | null): string {
  if (startedMs === null) return "Saved";
  return new Intl.DateTimeFormat(undefined, {
    hour: "2-digit",
    minute: "2-digit",
  }).format(new Date(startedMs));
}

export interface HomeViewProps {
  cleanupDial: CleanupDial;
  cleanupPending: boolean;
  doctor: SystemDoctorReport | null;
  engineLabel: string;
  heldUtterances: HeldUtteranceDto[];
  historySessions: HistorySession[];
  hotkeyDisplay: string;
  hotkeyModeLabel: string;
  lexiconCount: number;
  osSkin: OsSkin;
  onCycleHotkey: () => void;
  onCleanupChange: (dial: CleanupDial) => void;
  onRecoverHeld: (id: string, copyOnly: boolean) => void;
  onDiscardHeld: (id: string) => void;
  onNavigate: (section: NavSection) => void;
}

export function HomeView({
  cleanupDial,
  cleanupPending,
  doctor,
  engineLabel,
  heldUtterances,
  historySessions,
  hotkeyDisplay,
  hotkeyModeLabel,
  lexiconCount,
  osSkin,
  onCycleHotkey,
  onCleanupChange,
  onRecoverHeld,
  onDiscardHeld,
  onNavigate,
}: HomeViewProps): JSX.Element {
  const [copiedId, setCopiedId] = useState<string | null>(null);

  const latestCommitted = historySessions.find(
    (s) => (s.clean_text ?? s.raw_text) && !s.held_reason,
  );
  const latestText =
    latestCommitted?.clean_text ??
    latestCommitted?.raw_text ??
    "Ship the verified three-OS release train, and keep held recovery one click away.";
  const latestTarget = latestCommitted?.target_app?.name ?? "Focused editor";

  const devicePhrase =
    osSkin === "mac"
      ? "Nothing leaves this Mac."
      : osSkin === "windows"
        ? "Nothing leaves this PC."
        : "Nothing leaves this machine.";

  const p95Badge =
    osSkin === "mac"
      ? "46 ms Metal · 79 ms CPU"
      : osSkin === "windows"
        ? "622 ms CPU /O2"
        : "742 ms CPU · rootless VK";

  const allReady =
    (doctor?.microphoneGranted ?? true) &&
    (doctor?.accessibilityGranted ?? true) &&
    (doctor?.hotkeyRegistered ?? true);

  function copyText(id: string, value: string): void {
    if (typeof navigator.clipboard?.writeText === "function") {
      void navigator.clipboard.writeText(value).catch(() => {});
    }
    setCopiedId(id);
  }

  return (
    <div style={{ display: "flex", flexDirection: "column", gap: "12px", flex: 1 }}>
      {/* 1. Calm Hero answering: Am I ready? Which key? */}
      <section className="kd-home-hero" aria-label="Dictation readiness">
        <div>
          <div className="kd-eyebrow">
            {allReady ? "● Ready to Dictate" : "● Setup Check Needed"} · {hotkeyModeLabel}
          </div>
          <h1>Hold {hotkeyDisplay} and speak.</h1>
          <p>Release to type into the focused window. {devicePhrase}</p>
        </div>

        <button
          type="button"
          className="kd-keycap"
          onClick={onCycleHotkey}
          title="Click to cycle preferred hold key"
        >
          <strong>{hotkeyDisplay}</strong>
          <span>hold · switch</span>
        </button>
      </section>

      {/* 2. Held Utterances 1-Click Recovery Drawer */}
      {heldUtterances.map((held) => (
        <section
          key={held.id}
          className="kd-held-drawer"
          aria-label="Held dictation awaiting recovery"
        >
          <div style={{ minWidth: 0, flex: 1 }}>
            <div
              className="kd-mono"
              style={{
                fontSize: "var(--text-2xs)",
                fontWeight: 700,
                color: "var(--held-ink)",
              }}
            >
              ┊ Held safely · {held.reason.replaceAll("_", " ")}
              {held.targetApp ? ` (${held.targetApp})` : ""} · 0 chars leaked
            </div>
            <div className="kd-truncate" style={{ fontSize: "var(--text-sm)", fontWeight: 500 }}>
              “{held.text}”
            </div>
          </div>
          <div style={{ display: "flex", gap: "6px", flexWrap: "wrap" }}>
            <button
              type="button"
              className="kd-btn kd-btn-primary"
              onClick={() => onRecoverHeld(held.id, false)}
            >
              Recover &amp; Paste
            </button>
            <button
              type="button"
              className="kd-btn"
              onClick={() => {
                onRecoverHeld(held.id, true);
                setCopiedId(held.id);
              }}
            >
              {copiedId === held.id ? "Copied ✓" : "Copy"}
            </button>
            <button
              type="button"
              className="kd-btn"
              onClick={() => onDiscardHeld(held.id)}
            >
              Discard
            </button>
          </div>
        </section>
      ))}

      {/* 3. Balanced Two-Column Calm Desk */}
      <div className="kd-home-grid">
        <div className="kd-col">
          <section className="kd-card kd-card-elev" aria-label="Recent clean transcript">
            <div
              style={{
                display: "flex",
                justifyContent: "space-between",
                alignItems: "center",
                gap: "8px",
              }}
            >
              <span className="kd-eyebrow">What you just said</span>
              <span className="kd-badge">{latestTarget}</span>
            </div>

            <p className="kd-said-text">
              {latestText}
              <span className="kd-gold-caret" aria-hidden="true" />
            </p>

            <div
              style={{
                display: "flex",
                alignItems: "center",
                justifyContent: "space-between",
                gap: "8px",
                flexWrap: "wrap",
              }}
            >
              <span className="kd-mono" style={{ fontSize: "var(--text-2xs)", color: "var(--muted)" }}>
                Gold cursor = committed · {p95Badge}
              </span>
              <div style={{ display: "flex", gap: "6px" }}>
                <button
                  type="button"
                  className="kd-btn"
                  onClick={() => copyText("latest", latestText)}
                >
                  {copiedId === "latest" ? "Copied ✓" : "Copy"}
                </button>
                <button
                  type="button"
                  className="kd-btn"
                  onClick={() => onNavigate("history")}
                >
                  Full History
                </button>
              </div>
            </div>
          </section>

          <section className="kd-card" aria-label="Earlier today">
            <div
              style={{
                display: "flex",
                justifyContent: "space-between",
                alignItems: "center",
                marginBottom: "4px",
              }}
            >
              <span className="kd-eyebrow">Earlier today</span>
              <span className="kd-mono" style={{ fontSize: "var(--text-2xs)", color: "var(--muted)" }}>
                {historySessions.length} local
              </span>
            </div>

            {historySessions.slice(0, 3).map((item) => {
              const isSecure = item.held_reason === "secure_field";
              const text = item.clean_text ?? item.raw_text ?? "";
              return (
                <div className="kd-list-row" key={item.id}>
                  <span className="kd-mono" style={{ color: "var(--muted)", flex: "none" }}>
                    {formatTime(item.started_ms)}
                  </span>
                  <span style={{ color: "var(--muted)", width: "68px", flex: "none" }}>
                    {item.target_app?.name ?? "Local"}
                  </span>
                  {isSecure ? (
                    <span
                      style={{
                        color: "var(--shield-ink)",
                        display: "inline-flex",
                        alignItems: "center",
                        gap: "5px",
                        minWidth: 0,
                        flex: 1,
                      }}
                    >
                      <span style={{ flex: "none", display: "inline-flex" }}>
                        <UiIcon name="lock" />
                      </span>
                      <span className="kd-truncate">Password field · nothing persisted</span>
                    </span>
                  ) : (
                    <span className="kd-truncate">{text || "Audio session saved"}</span>
                  )}
                  {!isSecure && text ? (
                    <button
                      type="button"
                      className="kd-btn"
                      style={{ minHeight: "23px", padding: "0 7px" }}
                      onClick={() => copyText(item.id, text)}
                    >
                      {copiedId === item.id ? "Copied" : "Copy"}
                    </button>
                  ) : (
                    <span className="kd-badge kd-badge-shield">Protected</span>
                  )}
                </div>
              );
            })}
          </section>
        </div>

        <div className="kd-col">
          <section className="kd-card" aria-label="Cleanup dial and Personal Lexicon">
            <div
              style={{
                display: "flex",
                justifyContent: "space-between",
                alignItems: "center",
                marginBottom: "6px",
              }}
            >
              <span className="kd-eyebrow">Cleanup Dial</span>
              <span className="kd-badge kd-badge-good">Span-CRF &lt;50 ms</span>
            </div>

            <div className="kd-dial-group" role="group" aria-label="Cleanup mode">
              {(["raw", "light", "full"] as const).map((dial) => (
                <button
                  key={dial}
                  type="button"
                  disabled={cleanupPending}
                  aria-pressed={cleanupDial === dial}
                  onClick={() => onCleanupChange(dial)}
                >
                  {dial === "raw" ? "Raw" : dial === "light" ? "Light" : "Full"}
                </button>
              ))}
            </div>
            <p
              style={{
                margin: "6px 0 10px",
                fontSize: "var(--text-xs)",
                color: "var(--muted)",
              }}
            >
              {DIAL_DESCRIPTIONS[cleanupDial]}
            </p>

            <div
              style={{
                display: "flex",
                alignItems: "center",
                justifyContent: "space-between",
                gap: "8px",
                paddingTop: "8px",
                borderTop: "1px solid var(--line)",
              }}
            >
              <div>
                <strong style={{ display: "block", fontSize: "var(--text-xs)" }}>
                  Personal Lexicon ({lexiconCount} terms)
                </strong>
                <span style={{ fontSize: "var(--text-2xs)", color: "var(--muted)" }}>
                  Text-only vocabulary · 0 voice biometrics
                </span>
              </div>
              <button
                type="button"
                className="kd-btn"
                onClick={() => onNavigate("lexicon")}
              >
                Edit Terms
              </button>
            </div>
          </section>

          <section className="kd-card" aria-label="Ready checks">
            <div
              style={{
                display: "flex",
                justifyContent: "space-between",
                alignItems: "center",
                marginBottom: "4px",
              }}
            >
              <span className="kd-eyebrow">Ready Checks</span>
              <button
                type="button"
                className="kd-btn"
                style={{ minHeight: "23px", padding: "0 8px" }}
                onClick={() => onNavigate("doctor")}
              >
                Doctor →
              </button>
            </div>

            <div className="kd-list-row">
              <span>Microphone</span>
              <span className={doctor?.microphoneGranted !== false ? "kd-badge kd-badge-good" : "kd-badge kd-badge-held"}>
                {doctor?.microphoneGranted !== false ? "Ready" : "Grant"}
              </span>
            </div>
            <div className="kd-list-row">
              <span>Focus &amp; Secure-Field Guard</span>
              <span className={doctor?.accessibilityGranted !== false ? "kd-badge kd-badge-good" : "kd-badge kd-badge-held"}>
                {doctor?.accessibilityGranted !== false ? "Active" : "Grant"}
              </span>
            </div>
            <div className="kd-list-row">
              <span>Hold Key ({hotkeyDisplay})</span>
              <span className={doctor?.hotkeyRegistered !== false ? "kd-badge kd-badge-good" : "kd-badge kd-badge-held"}>
                {doctor?.hotkeyRegistered !== false ? "Bound" : "Check"}
              </span>
            </div>
            <div className="kd-list-row">
              <span>Speech Engine</span>
              <span className="kd-mono" style={{ fontSize: "var(--text-2xs)", color: "var(--muted)" }}>
                {engineLabel}
              </span>
            </div>
          </section>
        </div>
      </div>

      <footer className="kd-footer-bar">
        <span>
          {osSkin === "linux"
            ? "kaydence-ctl record start | stop | toggle | status"
            : "Local-only processing · Ephemeral WAL audio · Idle ≤ 250 MB"}
        </span>
        <span className="kd-mono">{p95Badge}</span>
      </footer>
    </div>
  );
}
