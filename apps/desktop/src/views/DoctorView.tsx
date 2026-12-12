import { useRef, useState } from "react";
import { Modal } from "../components/Modal";
import type {
  OsSkin,
  RedactedDiagnosticsBundle,
  SystemDoctorReport,
} from "../types/ipc";

const HYPRLAND_SNIPPET = `if o.cmd_present("kaydence-ctl") then
  o.bind("F10", "Kaydence: start dictation", "kaydence-ctl record start")
  o.bind("F10", "Kaydence: stop dictation", "kaydence-ctl record stop", { release = true })
  o.bind("SUPER + ALT + D", "Kaydence: toggle dictation", "kaydence-ctl record toggle")
end`;

const WAYBAR_SNIPPET = `"custom/kaydence": {
  "exec": "kaydence-ctl record status",
  "interval": 2,
  "return-type": "json",
  "on-click": "kaydence-ctl record toggle"
}`;

export interface DoctorViewProps {
  doctor: SystemDoctorReport | null;
  osSkin: OsSkin;
  onRefreshDoctor: () => Promise<void>;
  onOpenOsSettings: (requirementId: string) => Promise<string>;
  onExportDiagnostics: () => Promise<RedactedDiagnosticsBundle>;
}

export function DoctorView({
  doctor,
  osSkin,
  onRefreshDoctor,
  onOpenOsSettings,
  onExportDiagnostics,
}: DoctorViewProps): JSX.Element {
  const [note, setNote] = useState<string | null>(null);
  const [refreshing, setRefreshing] = useState(false);
  const [diagBundle, setDiagBundle] = useState<RedactedDiagnosticsBundle | null>(null);
  const [diagOpen, setDiagOpen] = useState(false);
  const [copiedKey, setCopiedKey] = useState<string | null>(null);
  const exportBtnRef = useRef<HTMLButtonElement | null>(null);

  async function handleOpenSettings(reqId: string): Promise<void> {
    const msg = await onOpenOsSettings(reqId);
    setNote(msg);
  }

  async function handleExport(trigger: HTMLButtonElement): Promise<void> {
    exportBtnRef.current = trigger;
    const bundle = await onExportDiagnostics();
    setDiagBundle(bundle);
    setDiagOpen(true);
  }

  function copySnippet(key: string, text: string): void {
    if (typeof navigator.clipboard?.writeText === "function") {
      void navigator.clipboard.writeText(text).catch(() => {});
    }
    setCopiedKey(key);
  }

  function downloadDiagnosticsJson(): void {
    if (!diagBundle) return;
    const blob = new Blob([diagBundle.jsonPayload], { type: "application/json" });
    const url = URL.createObjectURL(blob);
    const link = document.createElement("a");
    link.href = url;
    link.download = `redacted-diagnostics-${diagBundle.os}.json`;
    link.click();
    URL.revokeObjectURL(url);
  }

  return (
    <div style={{ display: "flex", flexDirection: "column", gap: "12px" }}>
      <header className="kd-view-head">
        <div>
          <div className="kd-eyebrow">Live Permission, Hotkey &amp; Privacy Doctor (D10 · D11)</div>
          <h1>System Doctor</h1>
          <p>
            One-click OS permission deep links, platform hotkey backend verification, and
            zero-transcript redacted diagnostics export.
          </p>
        </div>
        <div style={{ display: "flex", gap: "6px", flexWrap: "wrap" }}>
          <button
            type="button"
            className="kd-btn"
            disabled={refreshing}
            onClick={() => {
              setRefreshing(true);
              void onRefreshDoctor().finally(() => setRefreshing(false));
            }}
          >
            {refreshing ? "Checking…" : "Re-probe System"}
          </button>
          <button
            type="button"
            className="kd-btn kd-btn-primary"
            onClick={(e) => void handleExport(e.currentTarget)}
          >
            Export Redacted Diagnostics
          </button>
        </div>
      </header>

      {note ? (
        <div className="kd-card" role="status" style={{ fontSize: "var(--text-xs)" }}>
          {note}
        </div>
      ) : null}

      <div className="kd-three-col">
        <section className="kd-card" aria-label="Audio and TCC permissions">
          <div className="kd-eyebrow">1 · Permissions</div>
          <div className="kd-list-row">
            <div>
              <strong style={{ display: "block" }}>Microphone Capture</strong>
              <span style={{ color: "var(--muted)" }}>
                {osSkin === "mac"
                  ? "CoreAudio input"
                  : osSkin === "windows"
                    ? "WASAPI default device"
                    : "PipeWire / PulseAudio"}
              </span>
            </div>
            {doctor?.microphoneGranted ? (
              <span className="kd-badge kd-badge-good">Granted</span>
            ) : (
              <button
                type="button"
                className="kd-btn kd-btn-primary"
                onClick={() => void handleOpenSettings("microphone")}
              >
                Open Settings
              </button>
            )}
          </div>

          <div className="kd-list-row">
            <div>
              <strong style={{ display: "block" }}>
                {osSkin === "mac"
                  ? "Accessibility (TCC)"
                  : osSkin === "windows"
                    ? "UI Automation + SendInput"
                    : "Rootless Wayland VK + AT-SPI"}
              </strong>
              <span style={{ color: "var(--muted)" }}>Focus binding &amp; password refusal</span>
            </div>
            {doctor?.accessibilityGranted ? (
              <span className="kd-badge kd-badge-good">Verified</span>
            ) : (
              <button
                type="button"
                className="kd-btn kd-btn-primary"
                onClick={() => void handleOpenSettings("accessibility")}
              >
                Grant Access
              </button>
            )}
          </div>

          {osSkin === "mac" && (
            <div style={{ marginTop: "8px", display: "flex", gap: "6px", flexWrap: "wrap" }}>
              <button
                type="button"
                className="kd-btn"
                onClick={() => void handleOpenSettings("accessibility")}
              >
                Accessibility Pane ↗
              </button>
              <button
                type="button"
                className="kd-btn"
                onClick={() => void handleOpenSettings("input_monitoring")}
              >
                Input Monitoring ↗
              </button>
            </div>
          )}
        </section>

        <section className="kd-card" aria-label="Hotkey backend probe">
          <div className="kd-eyebrow">2 · Hotkey Doctor</div>
          <div className="kd-list-row">
            <span>Primary Hold Key</span>
            <span className="kd-badge kd-badge-good">
              {doctor?.defaultHotkey ?? (osSkin === "linux" ? "F10" : "RightAlt")}
            </span>
          </div>
          <div className="kd-list-row">
            <span>Fallback Chord</span>
            <code style={{ fontSize: "var(--text-2xs)" }}>
              {doctor?.fallbackHotkey ?? "Control+Space"}
            </code>
          </div>
          <p style={{ margin: "6px 0 0", fontSize: "var(--text-xs)", color: "var(--muted)" }}>
            Backend: <strong style={{ color: "var(--ink)" }}>{doctor?.hotkeyBackend ?? "Unavailable"}</strong>
          </p>
        </section>

        <section className="kd-card" aria-label="Security and WAL posture">
          <div className="kd-eyebrow">3 · Privacy Guards</div>
          <div className="kd-list-row">
            <span>Secure Input Active</span>
            <span className={doctor?.secureInputActive ? "kd-badge kd-badge-shield" : "kd-badge kd-badge-good"}>
              {!doctor ? "Unavailable" : doctor.secureInputActive ? "Protected Hold" : "Clear"}
            </span>
          </div>
          <div className="kd-list-row">
            <span>Ephemeral WAL Audio</span>
            <span className="kd-badge kd-badge-good">
              {!doctor ? "Unavailable" : doctor.ephemeralWalEnabled ? "Unlink on Inject" : "Standard"}
            </span>
          </div>
          <div className="kd-list-row">
            <span>Local File Mode</span>
            <code style={{ fontSize: "var(--text-2xs)" }}>0700 dir / 0600 db</code>
          </div>
        </section>
      </div>

      <div className="kd-two-col">
        <section className="kd-card" aria-label="Platform diagnostics notes">
          <div className="kd-eyebrow">Verified Platform Posture</div>
          {(doctor?.notes ?? []).map((line) => (
            <div className="kd-list-row" key={line}>
              <span>✓ {line}</span>
            </div>
          ))}
        </section>

        <section className="kd-card" aria-label="Linux Hyprland and Waybar integration">
          <div
            style={{
              display: "flex",
              justifyContent: "space-between",
              alignItems: "center",
              marginBottom: "6px",
            }}
          >
            <span className="kd-eyebrow">Omarchy / Hyprland &amp; Waybar Config</span>
            <div style={{ display: "flex", gap: "5px" }}>
              <button
                type="button"
                className="kd-btn"
                style={{ minHeight: "23px" }}
                onClick={() => copySnippet("hypr", HYPRLAND_SNIPPET)}
              >
                {copiedKey === "hypr" ? "Copied Lua ✓" : "Copy Lua Bind"}
              </button>
              <button
                type="button"
                className="kd-btn"
                style={{ minHeight: "23px" }}
                onClick={() => copySnippet("waybar", WAYBAR_SNIPPET)}
              >
                {copiedKey === "waybar" ? "Copied JSON ✓" : "Copy Waybar"}
              </button>
            </div>
          </div>
          <pre className="kd-code-box">{HYPRLAND_SNIPPET}</pre>
        </section>
      </div>

      {diagOpen && diagBundle ? (
        <Modal
          className="kd-dialog-backdrop"
          labelledBy="kd-diag-modal-title"
          onDismiss={() => setDiagOpen(false)}
          opener={exportBtnRef.current}
        >
          <section className="kd-dialog-panel">
            <div style={{ display: "flex", justifyContent: "space-between", alignItems: "center" }}>
              <div>
                <div className="kd-eyebrow">D11 · Local Support Bundle</div>
                <h2 id="kd-diag-modal-title" style={{ margin: "2px 0 0", fontSize: "var(--text-lg)" }}>
                  Redacted Diagnostics Preview
                </h2>
              </div>
              <button type="button" className="kd-btn" onClick={() => setDiagOpen(false)}>
                Close
              </button>
            </div>

            <div className="kd-badge kd-badge-good" style={{ alignSelf: "flex-start" }}>
              {diagBundle.privacyAttestation}
            </div>

            <pre className="kd-code-box">{diagBundle.jsonPayload}</pre>

            <div style={{ display: "flex", justifyContent: "flex-end", gap: "8px" }}>
              <button
                type="button"
                className="kd-btn"
                onClick={() => copySnippet("diag", diagBundle.jsonPayload)}
              >
                {copiedKey === "diag" ? "Copied JSON ✓" : "Copy JSON"}
              </button>
              <button
                type="button"
                className="kd-btn kd-btn-primary"
                onClick={downloadDiagnosticsJson}
              >
                Download .json
              </button>
            </div>
          </section>
        </Modal>
      ) : null}
    </div>
  );
}
