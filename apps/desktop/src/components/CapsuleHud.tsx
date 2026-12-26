import { useEffect, useState } from "react";
import { BrandGlyphMonoV3 } from "./BrandMark";
import { Draft, type ListeningView } from "./Listening";
import { isTauriRuntime, type CapsuleStateSnapshot, type NavSection } from "../types/ipc";

interface Props {
  capsule: CapsuleStateSnapshot;
  view: ListeningView;
  enabled: boolean;
  pinned: boolean;
  onPin: () => void;
  onKeepRefused: () => void;
  onDiscardRefused: () => void;
  onNavigate: (section: NavSection) => void;
  hotkeyLabel: string;
  toggle: boolean;
  onDismiss: () => void;
}

export function CapsuleHud({ capsule: c, view, enabled, pinned, onPin, onKeepRefused,
  onDiscardRefused, onNavigate, hotkeyLabel, toggle, onDismiss }: Props): JSX.Element {
  const [clock, setClock] = useState(Date.now);
  useEffect(() => {
    if (c.state !== "refused") return;
    setClock(Date.now());
    const interval = window.setInterval(() => setClock(Date.now()), 250);
    return () => window.clearInterval(interval);
  }, [c.state, c.utteranceId]);
  const seconds = Math.max(0, Math.min(15, Math.ceil(((c.expiresAtMs ?? 0) - clock) / 1000)));
  const showing = c.state === "listening" && enabled && view !== "compact";
  const status = {
    idle: isTauriRuntime() ? (enabled ? "Live drafts on" : "Local dictation") : "Preview · sample data",
    arming: "Opening microphone…",
    listening: showing ? "Listening · draft" : "Listening",
    processing: "Transcribing locally…",
    delivered: c.reason?.replace(/^Inserted\./, "Sent.") || "Sent",
    held: "Held for review",
    refused: "Protected field · delivery stopped",
    permission_needed: "Permission needed",
    error: "Notice",
    model_loading: "Loading local model…",
  }[c.state];
  return (
    <header className="kd-capsule-dock" aria-label="Dictation status">
      <div className="ls-status" data-state={c.state}>
        <BrandGlyphMonoV3 size={19} />
        <strong role="status" title={c.state === "delivered" ? c.reason || "Sent to the app. Check the text in its destination." : undefined}>{status}</strong>
        {c.state === "idle" && hotkeyLabel !== "Check shortcut" && <span>{toggle ? "Press" : "Hold"} {hotkeyLabel}</span>}
        {c.state === "listening" && c.rms != null &&
          <meter min={0} max={1} value={c.rms} aria-label="Microphone level" />}
        {c.state === "delivered" && <span className="kd-truncate">{c.text}</span>}
        {(c.state === "held" || c.state === "permission_needed") && !pinned &&
          <button className="ls-link" onClick={() => onNavigate(c.state === "held" ? "home" : "doctor")}>
            {c.state === "held" ? "Review" : "Check access"}</button>}
        {c.state === "refused" && !c.utteranceId &&
          <button className="ls-link" onClick={onDismiss}>Dismiss</button>}
        {c.state === "refused" && c.utteranceId && seconds > 0 && <>
          <span>{seconds}s</span>
          <button className="kd-btn" onClick={onDiscardRefused}>Discard</button>
          <button className="kd-btn" onClick={onKeepRefused}>Keep held</button>
        </>}
        {c.state === "error" && <>
          <span>{c.reason}</span>
          <button className="ls-link" onClick={onDismiss}>Dismiss</button>
        </>}
        {c.state === "processing" && <span className="kd-shimmer" aria-hidden="true"><span /></span>}
        <button className="ls-link ls-pin" type="button" aria-pressed={pinned} onClick={onPin}>
          {pinned ? "Expand" : isTauriRuntime() ? "Pin strip" : "Preview strip"}
        </button>
      </div>
      {showing && (c.text ? <Draft key={c.utteranceId} view={view} text={c.text} /> :
        <span className="ls-quiet">Drafts appear only in a verified editable field.</span>)}
      {pinned && c.state === "idle" && <p className="ls-quiet">
        {enabled ? "Focus an editable field to see a draft here." : "Expand to enable live drafts."}
      </p>}
    </header>
  );
}
