import { invoke } from "@tauri-apps/api/core";
import { useMicrophoneStatus } from "./useMicrophoneStatus";
import { useEffect, useState } from "react";
import { BrandGlyphMonoV3, BrandMarkV3 } from "./BrandMark";
import { Draft, type ListeningView } from "./Listening";
import { isTauriRuntime, type CapsuleStateSnapshot, type NavSection, type OsSkin } from "../types/ipc";

interface Props {
  os: OsSkin;
  heldCount: number;
  heldUnavailable: boolean;
  onReview: () => void;
  changingLayout: boolean;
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

// These shapes show the magnitude of the latest level, never a synthetic
// recording. No samples or draft text are buffered here.
function Level({ os, rms }: { os: OsSkin; rms?: number | null }): JSX.Element | null {
  if (rms == null || !Number.isFinite(rms)) return null;
  const level = Math.min(1, Math.sqrt(Math.max(0, rms)) * 2.5);
  return (
    <svg viewBox="0 0 112 32" className="voice-level" preserveAspectRatio="none"
      role="meter" aria-label="Microphone level" aria-valuenow={Math.round(level * 100)}
      aria-valuemin={0} aria-valuemax={100}>
      {os === "mac" ? Array.from({ length: 15 }, (_, i) => {
        const height = (i - 7) * 2.1 * level;
        return <path key={i} d={`M0 16 C19 16 21 ${16-height} 32 ${16-height}
          S49 16 57 16 S70 ${16+height} 80 ${16+height} S98 16 112 16`}
          fill="none" stroke="currentColor" strokeWidth=".8" opacity=".75" />;
      }) : (os === "windows" ? [3,7,12,15,9,5,3] : [2,4,6,3,12,7,14,9,3,5,9,4,7,3,5,10,4,6,4,3,2,4,2]).map((h, i) => {
        const half = 1 + h * level;
        return <rect key={i} x={os === "windows" ? 21+i*11 : i*4.9} y={16-half}
          width={os === "windows" ? 5 : 3} height={half*2} rx={os === "windows" ? 2.5 : 0} fill="currentColor" />;
      })}
    </svg>
  );
}

function ListeningTime(): JSX.Element {
  const [start] = useState(() => performance.now());
  const [seconds, update] = useState(0);
  useEffect(() => {
    const tick = window.setInterval(() => update(Math.floor((performance.now() - start) / 1000)), 1000);
    return () => window.clearInterval(tick);
  }, [start]);
  return <time className="voice-clock" aria-label="Listening time">{Math.floor(seconds / 60)}:{String(seconds % 60).padStart(2, "0")}</time>;
}

function Mic(): JSX.Element {
  return <svg aria-hidden="true" width="17" height="17" viewBox="0 0 20 20" fill="none" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round">
    <rect x="7" y="1.5" width="6" height="11" rx="3" /><path d="M4 9a6 6 0 0012 0M10 15v3M7 18h6" />
  </svg>;
}

function LocalIndicator({ os }: { os: OsSkin }): JSX.Element {
  return <span className="voice-local"><svg aria-hidden="true" width="14" height="16" viewBox="0 0 16 18" fill="none" stroke="currentColor" strokeWidth="1.6">
    <path d="M4 8V6a4 4 0 0 1 8 0v2" /><rect x="2" y="8" width="12" height="8" rx="2" />
  </svg>{os === "mac" ? "On this Mac" : "Local"}</span>;
}

export function CapsuleHud({ os, heldCount, heldUnavailable, onReview, changingLayout, capsule: c, view, enabled, pinned, onPin, onKeepRefused,
  onDiscardRefused, onNavigate, hotkeyLabel, toggle, onDismiss }: Props): JSX.Element {
  const token = c.state === "listening" && isTauriRuntime() ? c.utteranceId ?? "" : "";
  const input = useMicrophoneStatus(token);
  const [failedToken, setFailedToken] = useState("");
  const [clock, setClock] = useState(Date.now);
  useEffect(() => {
    if (c.state !== "refused") return;
    setClock(Date.now());
    const interval = window.setInterval(() => setClock(Date.now()), 250);
    return () => window.clearInterval(interval);
  }, [c.state, c.utteranceId]);
  const seconds = Math.max(0, Math.min(15, Math.ceil(((c.expiresAtMs ?? 0) - clock) / 1000)));
  const paused = input?.paused;
  const interrupted = input?.fault || input?.stalled || !!input?.dropped_input_samples;
  const showing = enabled && view !== "compact" && !paused && !interrupted;
  const pauseFailed = token && failedToken === token;
  async function pause() {
    if (!token || !input) return;
    setFailedToken("");
    try { await invoke("pause_dictation", { token, paused: !input.paused }); }
    catch { setFailedToken(token); }
  }
  const pinControl = <button className="ls-link ls-pin" type="button" aria-pressed={pinned} disabled={changingLayout} onClick={onPin}>
    {pinned ? "Expand" : isTauriRuntime() ? "Pin strip" : "Preview strip"}
  </button>;
  if (c.state === "listening") {
    return (
      <header className="kd-capsule-dock voice-dock" aria-label="Dictation status">
        <div className="voice-strip" data-style={view} data-showing={showing}>
          {pinned && <BrandMarkV3 className="voice-logo" />}
          {!paused && !interrupted && <Level os={os} rms={c.rms} />}
          <div className="voice-label">
            <Mic /><strong role="status">{paused ? "Paused" : interrupted ? "Check mic" : "Listening"}</strong>
            <ListeningTime key={c.utteranceId} />
          </div>
          <LocalIndicator os={os} />
          <div className="voice-actions">
            {input && !input.fault && <button className="ls-link" type="button" onClick={() => void pause()}>
              {paused ? "Resume" : "Pause"}
            </button>}
            {pinControl}
          </div>
          {(paused || pauseFailed || interrupted) && <span className="voice-words ls-quiet" role="status">
            {pauseFailed ? "Couldn’t change the recording. Check the microphone." :
              paused ? "The microphone stays open. Paused audio is discarded." : "Input interrupted. Check your microphone."}
          </span>}
          {showing && !pauseFailed && <div className="voice-words" aria-label="Live draft">
            {c.text ? <Draft key={c.utteranceId} view={view} text={c.text} /> :
              <span className="ls-quiet">Drafts appear only in a verified editable field.</span>}
          </div>}
        </div>
      </header>
    );
  }
  const status = {
    idle: isTauriRuntime() ? (enabled ? "Live drafts on" : "Local dictation") : "Preview · sample data",
    arming: "Opening microphone…",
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
        {c.state === "delivered" && !pinned && <span className="kd-truncate">{c.text}</span>}
        {(heldUnavailable || heldCount > 0) && ["idle","held","delivered","error","permission_needed"].includes(c.state) &&
          <button className="ls-link voice-review" type="button" onClick={onReview} disabled={changingLayout}>
            {heldUnavailable ? "Reload held drafts" : `Review held (${heldCount})`}</button>}
        {c.state === "permission_needed" && !pinned &&
          <button className="ls-link" onClick={() => onNavigate("doctor")}>Check access</button>}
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
        {pinControl}
      </div>
      {pinned && c.state === "idle" && <p className="ls-quiet">
        {enabled ? "Focus an editable field to see a draft here." : "Expand to enable live drafts."}
      </p>}
    </header>
  );
}
