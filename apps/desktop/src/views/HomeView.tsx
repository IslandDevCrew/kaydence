import { useState, type ReactNode } from "react";
import { Modal } from "../components/Modal";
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
  onCycleHotkey: () => void;
  onCleanupChange: (dial: CleanupDial) => void;
  onRecoverHeld: (id: string, copyOnly: boolean) => void;
  onDiscardHeld: (id: string) => void;
  onNavigate: (section: NavSection) => void;
  children: ReactNode;
}

export function HomeView({ cleanupDial, cleanupPending, doctor, modelReady, shortcutError, heldUtterances,
  historySessions, hotkeyDisplay, toggle, editor, allowTeaching, toolbar, onCycleHotkey, onCleanupChange,
  onRecoverHeld, onDiscardHeld, onNavigate, children }: Props): JSX.Element {
  const [copy, setCopy] = useState("");
  const [teaching, teach] = useState<{ id: string; opener: HTMLButtonElement } | null>(null);
  const latest = historySessions.find(s => s.injected_method && !s.failure && !s.held_reason);
  const text = latest?.clean_text ?? latest?.raw_text;
  const canTeach = allowTeaching && editor.enabled && Boolean(text);
  if (teaching && (!canTeach || latest?.id !== teaching.id)) teach(null);
  const checks = [
    ["Speech model", modelReady],
    ["Microphone", doctor?.microphoneGranted],
    ["Text access", doctor?.accessibilityGranted],
    ["Shortcut", doctor?.hotkeyRegistered],
  ] as const;
  const ready = checks.every(([, ok]) => ok) && !doctor?.secureInputActive;
  return (
    <div className="ls-home">
      <section className="kd-home-hero" aria-label="Dictation readiness">
        <div>
          <h1>{hotkeyDisplay === "Check shortcut" ? "Check your shortcut." :
            <>{toggle ? "Press" : "Hold"} {hotkeyDisplay} and speak.</>}</h1>
          <p>{shortcutError || <>{toggle ? "Press again" : "Release"} to insert the final text. Drafts can change.</>}</p>
        </div>
        <button type="button" className="kd-keycap" onClick={onCycleHotkey} title="Change shortcut">
          <strong>{hotkeyDisplay}</strong><span>Change key</span>
        </button>
      </section>
      {toolbar}
      {heldUtterances.map(held => (
        <section key={held.id} className="kd-held-drawer" aria-label="Held dictation">
          <div style={{ minWidth: 0, flex: 1 }}>
            <strong>Held · {held.reason.replaceAll("_", " ")}</strong>
            <div className="kd-truncate">{held.text}</div>
          </div>
          <button className="kd-btn" onClick={() => onRecoverHeld(held.id, false)}>Retry insert</button>
          <button className="kd-btn" onClick={() => onRecoverHeld(held.id, true)}>Copy</button>
          <button className="kd-btn" onClick={() => onDiscardHeld(held.id)}>Discard</button>
        </section>
      ))}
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
                  {ok ? "✓ Ready" : "Check →"}</button></div>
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
