import { useRef, useState } from "react";
import { Modal } from "../components/Modal";
import { isTauriRuntime } from "../types/ipc";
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
    try {
      setNote(await onOpenOsSettings(reqId));
    } catch {
      setNote("Couldn’t open system settings. Check your device’s privacy settings directly.");
    }
  }

  async function handleExport(trigger: HTMLButtonElement): Promise<void> {
    exportBtnRef.current = trigger;
    try {
      setDiagBundle(await onExportDiagnostics());
      setDiagOpen(true);
    } catch {
      setNote("Couldn’t create the local diagnostics file. Try again.");
    }
  }

  async function copySnippet(key: string, text: string): Promise<void> {
    try {
      await navigator.clipboard.writeText(text);
      setCopiedKey(key);
    } catch {
      setCopiedKey("failed-" + key);
    }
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

  const native = isTauriRuntime();
  const wayland = doctor?.hotkeyBackend === "linux_wayland_compositor_ctl_socket";
  const shortcut = doctor?.defaultHotkey === "RightAlt"
    ? (osSkin === "mac" ? "Right Option" : "Right Alt") : doctor?.defaultHotkey;
  const openMic = () => void handleOpenSettings("microphone");
  return (
    <div className="ls-doctor">
      <header className="kd-view-head">
        <div>
          <div className="kd-eyebrow">{native ? "Device checks" : "Sample device · Preview"}</div>
          <h1>System Doctor</h1>
          <p>{native ? "Check the path from your microphone to a text field."
            : "Open the desktop app to check this device."}</p>
        </div>
        <div className="ls-actions">
          <button type="button" className="kd-btn" disabled={refreshing || !native}
            onClick={() => {
              setRefreshing(true);
              setNote(null);
              void onRefreshDoctor().catch(() => setNote("Couldn’t check this device.")).finally(() => setRefreshing(false));
            }}>
            {refreshing ? "Checking…" : "Check again"}
          </button>
          <button type="button" className="kd-btn kd-btn-primary" disabled={!doctor}
            onClick={(e) => void handleExport(e.currentTarget)}>
            {native ? "View diagnostics" : "View sample"}
          </button>
        </div>
      </header>

      {(note || !doctor) && <p className="kd-card" role="status">{note ?? "Device checks unavailable. Check again."}</p>}

      <section className="kd-card" aria-label="Dictation checks">
        <div className="ls-doctor-check">
          <div>
            <strong>Microphone</strong>
            <p>{doctor?.microphoneGranted ? "Input was detected during this session."
              : "Open Dictate, select Try mic and say a short sentence."}</p>
          </div>
          {doctor?.microphoneGranted ? <span className="kd-badge kd-badge-good">Input detected</span>
            : <button className="kd-btn" disabled={!native} onClick={openMic}>
              {osSkin === "linux" ? "Audio help" : "Open settings"}
            </button>}
        </div>
        <div className="ls-doctor-check">
          <div>
            <strong>Dictation shortcut</strong>
            <p>{!doctor?.hotkeyRegistered ? "Check for a shortcut conflict before recording."
              : wayland ? "Use the shortcut assigned by your desktop."
              : <>Use <b>{shortcut}</b> to dictate. Choose a different key in Settings.</>}</p>
          </div>
          <span className={doctor?.hotkeyRegistered ? "kd-badge kd-badge-good" : "kd-badge"}>
            {doctor?.hotkeyRegistered ? (wayland ? "Desktop binding" : shortcut) : "Check shortcut"}
          </span>
        </div>
        <div className="ls-doctor-check">
          <div>
            <strong>{osSkin === "mac" ? "Accessibility" : "Text delivery"}</strong>
            <p>{osSkin === "mac" ? "Allow access for insertion and password-field checks."
              : doctor?.deliveryObserved ? "An insertion succeeded in this session. Access can vary by app."
              : "Dictate a test sentence into an empty text document. Check that it appears once."}</p>
          </div>
          {osSkin === "mac" ? doctor?.accessibilityGranted
            ? <span className="kd-badge kd-badge-good">Allowed</span>
            : <button className="kd-btn" disabled={!native} onClick={() => void handleOpenSettings("accessibility")}>Open Accessibility</button>
            : <span className={doctor?.deliveryObserved ? "kd-badge kd-badge-good" : "kd-badge"}>
              {doctor?.deliveryObserved ? "Sent this session" : "Untested"}
            </span>}
        </div>
      </section>

      <section className="kd-card" aria-label="Recording privacy">
        <div className="kd-eyebrow">Recording privacy</div>
        {doctor && <p>{doctor.ephemeralWalEnabled
          ? "Audio is removed after successful delivery. Held recordings may be kept for recovery."
          : "Audio retention is enabled. Review playback settings in History & Settings."}</p>}
        {doctor?.secureInputActive && <p role="status">Protected input is active. Switch to a regular text field.</p>}
      </section>

      {doctor && <section className="kd-card" aria-label="Platform guidance">
        <div className="kd-eyebrow">On this device</div>
        {doctor.notes.map(line => <p key={line}>{line}</p>)}
        {osSkin === "mac" && <div className="ls-actions">
          <button className="kd-btn" disabled={!native} onClick={() => void handleOpenSettings("input_monitoring")}>Input Monitoring</button>
        </div>}
      </section>}

      {osSkin === "linux" && <details className="kd-card">
        <summary>Hyprland bindings and Waybar</summary>
        <p>Make sure <code>kaydence-ctl</code> is on your path before adding these snippets.</p>
        <div className="ls-actions">
          <button className="kd-btn" onClick={() => void copySnippet("hypr", HYPRLAND_SNIPPET)}>
            {copiedKey === "hypr" ? "Copied bindings" : "Copy Lua bindings"}
          </button>
          <button className="kd-btn" onClick={() => void copySnippet("waybar", WAYBAR_SNIPPET)}>
            {copiedKey === "waybar" ? "Copied Waybar" : "Copy Waybar"}
          </button>
        </div>
        {copiedKey?.startsWith("failed-") && <p role="status">Select the text below to copy it manually.</p>}
        <pre className="kd-code-box">{HYPRLAND_SNIPPET}</pre>
        <pre className="kd-code-box">{WAYBAR_SNIPPET}</pre>
      </details>}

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
                <div className="kd-eyebrow">Local diagnostics</div>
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
            {copiedKey === "failed-diag" && <p role="status">Select the text above to copy it manually.</p>}

            <div style={{ display: "flex", justifyContent: "flex-end", gap: "8px" }}>
              <button
                type="button"
                className="kd-btn"
                onClick={() => void copySnippet("diag", diagBundle.jsonPayload)}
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
