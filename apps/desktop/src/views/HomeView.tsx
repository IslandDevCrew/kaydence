import { useState, type ReactNode } from "react";
import { Modal } from "../components/Modal";
import { HeldCards } from "../components/HeldCards";
import { LexiconForm, type RuleEditor } from "../components/LexiconForm";
import type { CleanupDial, HeldUtteranceDto, HistorySession, NavSection, SystemDoctorReport } from "../types/ipc";

const dials = {
  raw: "Keep the original transcription without cleanup.",
  light: "Remove common fillers and smooth punctuation.",
  full: "Uses Light rules in this build. Rewriting is unavailable.",
};
interface Props {
  cleanupDial: CleanupDial;
  cleanupPending: boolean;
  doctor: SystemDoctorReport | null;
  modelReady: boolean;
  shortcutError: string | null;
  heldUtterances: HeldUtteranceDto[];
  historySessions: HistorySession[];
  hotkeyDisplay: string;
  toggle: boolean;
  editor: RuleEditor;
  allowTeaching: boolean;
  toolbar?: ReactNode;
  modelSetup: ReactNode;
  onCycleHotkey: () => void;
  onCleanupChange: (dial: CleanupDial) => void;
  onRecoverHeld: (id: string, action: "copy" | "insert") => Promise<void>;
  onDiscardHeld: (id: string) => void;
  onNavigate: (section: NavSection) => void;
  children: ReactNode;
}

export function HomeView({ cleanupDial, cleanupPending, doctor, modelReady, shortcutError, heldUtterances,
  historySessions, hotkeyDisplay, toggle, editor, allowTeaching, toolbar, modelSetup, onCycleHotkey, onCleanupChange,
  onRecoverHeld, onDiscardHeld, onNavigate, children }: Props): JSX.Element {
  const [copy, setCopy] = useState("");
  const [teaching, teach] = useState<{ id: string; opener: HTMLButtonElement } | null>(null);
  const latest = historySessions.find(s => s.injected_method && !s.failure && !s.held_reason);
  const text = latest?.clean_text ?? latest?.raw_text;
  const canTeach = allowTeaching && editor.enabled && Boolean(text);
  const desktopShortcut = doctor?.hotkeyBackend === "linux_wayland_compositor_ctl_socket";
  const useDeliveryCheck = doctor?.os === "linux" || doctor?.os === "windows";
  if (teaching && (!canTeach || latest?.id !== teaching.id)) teach(null);
  const checks = [
    ["Speech model", modelReady],
    ["Microphone", doctor?.microphoneGranted],
    useDeliveryCheck ? ["Text delivery", doctor?.deliveryObserved] as const : ["Text access", doctor?.accessibilityGranted] as const,
    ["Shortcut", doctor?.hotkeyRegistered],
  ] as const;
  const ready = checks.every(([, ok]) => ok) && !doctor?.secureInputActive;
  return (
    <div className="ls-home">
      {!modelReady ? modelSetup : <section className="kd-home-hero" aria-label="Dictation readiness">
        <div>
          <h1>{hotkeyDisplay === "Check shortcut" ? "Check your shortcut." : desktopShortcut ? "Use your desktop shortcut." :
            <>{toggle ? "Press" : "Hold"} {hotkeyDisplay} and speak.</>}</h1>
          <p>{shortcutError || (desktopShortcut ? "The supplied Hyprland keys are F10 for hold and Super+Alt+D for toggle." : <>{toggle ? "Press again" : "Release"} to insert the final text. Drafts can change.</>)}</p>
        </div>
        <button type="button" className="kd-keycap" disabled={cleanupPending} onClick={desktopShortcut ? () => onNavigate("doctor") : onCycleHotkey} title={desktopShortcut ? "Shortcut setup" : "Change shortcut"}>
          <strong>{desktopShortcut ? "Wayland" : hotkeyDisplay}</strong><span>{desktopShortcut ? "Shortcut setup" : "Change key"}</span>
        </button>
      </section>}
      {modelReady && toolbar}
      <HeldCards entries={heldUtterances} onRecover={onRecoverHeld}
        onDiscard={onDiscardHeld} allowRetry={allowTeaching} />
      <div className="ls-layout">
        {children}
        <div className="ls-inspector">
          <section className="kd-card">
            <div className="kd-eyebrow">Cleanup</div>
            <div className="kd-dial-group" role="group" aria-label="Cleanup mode">
              {(["raw","light","full"] as const).map(dial => (
                <button key={dial} disabled={cleanupPending} aria-pressed={cleanupDial === dial}
                  onClick={() => onCleanupChange(dial)}>{dial[0].toUpperCase() + dial.slice(1)}</button>
              ))}
            </div>
            <p>{dials[cleanupDial]}</p>
            <button className="ls-link" onClick={() => onNavigate("lexicon")}>Personal Lexicon · {editor.enabled ? editor.entries.length : "Off"} →</button>
          </section>
          <section className="kd-card">
            <div className="ls-top"><span className="kd-eyebrow">{ready ? "Ready" : "Setup checks"}</span>
              <button className="ls-link" onClick={() => onNavigate("doctor")}>Doctor →</button></div>
            {checks.map(([name, ok]) => (
              <div key={name} className="ls-check"><span>{name}</span>
                <button className="ls-link" data-ready={Boolean(ok)} onClick={() => onNavigate(name === "Speech model" ? "history" : "doctor")}>
                  {ok ? (name === "Text delivery" ? "✓ Sent" : "✓ Ready") : "Check →"}</button></div>
            ))}
            {doctor?.secureInputActive && <p>Protected input is active.</p>}
          </section>
        </div>
      </div>
      <section className="ls-latest" aria-label="Recent dictation">
        <div className="ls-top">
          <span className="kd-eyebrow">Last sent</span>
          {latest && canTeach && <button className="ls-link" disabled={editor.busy}
            onClick={event => teach({ id: latest.id, opener: event.currentTarget })}>Teach correction</button>}
          <button className="ls-link" onClick={() => onNavigate("history")}>History →</button>
        </div>
        <div className="ls-top">
          <span className="kd-truncate">{text || "Your last sent dictation will appear here."}</span>
          {text && <button className="ls-link" onClick={async () => {
            try { await navigator.clipboard.writeText(text); setCopy("Copied"); }
            catch { setCopy("Copy unavailable"); }
            window.setTimeout(() => setCopy(""), 1800);
          }}>{copy || "Copy"}</button>}
        </div>
      </section>
      {teaching && canTeach && latest?.id === teaching.id && text && <Modal
        className="kd-dialog-backdrop" labelledBy="teach-heading" opener={teaching.opener}
        onDismiss={() => { if (!editor.busy) teach(null); }}>
        <section className="kd-dialog-panel">
          <div className="ls-top">
            <strong id="teach-heading">Teach a correction</strong>
            <button className="ls-link" disabled={editor.busy} onClick={() => teach(null)}>Cancel</button>
          </div>
          <LexiconForm editor={editor} transcript={text} onFinish={() => teach(null)} />
        </section>
      </Modal>}
    </div>
  );
}
