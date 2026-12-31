import { useLayoutEffect, useRef, useState } from "react";
import type { HeldUtteranceDto, OsSkin } from "../types/ipc";
import { BrandMarkV3 } from "./BrandMark";
import { retryDelayMs, retryStep, showRetry } from "./heldReview";
import "./HeldCards.css";

interface Props {
  appName: string;
  os: OsSkin;
  pinned: boolean;
  entries: HeldUtteranceDto[];
  open: boolean;
  onOpenChange: (open: boolean) => void;
  allowRetry: boolean;
  onRecover: (id: string, action: "copy" | "insert") => Promise<void>;
  onDiscard: (id: string) => Promise<void>;
}

const explanations: Record<string, string> = {
  focus_changed: "Window changed. Nothing was inserted.",
  no_focus: "No editable destination was available.",
  secure_field: "Protected input blocked delivery. Copy only.",
  delivery_unconfirmed: "Some text may have arrived. Check the destination before copying.",
};

function WindowsGlyph({ mac }: { mac: boolean }): JSX.Element {
  return <svg className="hr-windows" viewBox="0 0 40 36" aria-hidden="true" fill="none"
    stroke="currentColor" strokeWidth="2.25" strokeLinecap="round">
    <rect x="2" y="2" width="28" height="22" rx="4" />
    <rect x="10" y="12" width="28" height="22" rx="4" fill="var(--surface)" />
    {mac && <path d="M7 7h.1m4 0h.1m4 0h.1M15 17h.1m4 0h.1m4 0h.1" />}
  </svg>;
}

export function HeldCards(props: Props): JSX.Element | null {
  // Closing unmounts the whole review, including every armed timer.
  return props.open ? <Review {...props} /> : null;
}

function Review({ entries, os, pinned, appName, allowRetry, onOpenChange, onRecover, onDiscard }: Props): JSX.Element | null {
  // Pin the selected id. A refresh must never silently reveal a different draft.
  const [id, select] = useState(entries[0]?.id ?? "");
  const index = entries.findIndex(entry => entry.id === id);
  const held = entries[index];
  const [confirming, confirm] = useState(false);
  const [busy, setBusy] = useState(false);
  const [notice, setNotice] = useState("");
  const [retry, arm] = useState<{ until: number; deadline: number; draft: HeldUtteranceDto } | null>(null);
  const [seconds, count] = useState(5);
  const heading = useRef<HTMLHeadingElement>(null);
  const cancelButton = useRef<HTMLButtonElement>(null);
  const canRetry = held && showRetry(held);
  const valid = canRetry && allowRetry && !!retry && retry.draft.id === id &&
    retry.draft.text === held.text && retry.draft.targetApp === held.targetApp &&
    retry.draft.reason === held.reason;

  function cancelRetry() {
    arm(null);
    setNotice("Retry cancelled. Your draft is still held.");
  }

  async function act(action: "insert" | "copy" | "discard") {
    setBusy(true);
    setNotice("");
    confirm(false);
    arm(null);
    try {
      if (action === "discard") await onDiscard(id);
      else await onRecover(id, action);
    } catch {
      setNotice("Couldn’t verify the result. Check the destination before trying again.");
    } finally {
      setBusy(false);
    }
  }

  useLayoutEffect(() => {
    if (!held) onOpenChange(false);
  }, [held, onOpenChange]);

  useLayoutEffect(() => {
    heading.current?.focus();
  }, [id]);

  useLayoutEffect(() => {
    if (retry || confirming) cancelButton.current?.focus();
  }, [retry, confirming]);
  useLayoutEffect(() => {
    const escape = (event: KeyboardEvent) => {
      if (event.key !== "Escape" || event.defaultPrevented || busy || document.querySelector("dialog[open]")) return;
      event.preventDefault();
      if (retry) cancelRetry();
      else if (confirming) confirm(false);
      else onOpenChange(false);
    };
    window.addEventListener("keydown", escape);
    return () => window.removeEventListener("keydown", escape);
  }, [retry, confirming, busy, onOpenChange]);

  // Keep the countdown independent of unrelated parent re-renders. Invalidate
  // synchronously on close, a changed draft or a new capture.
  const submit = useRef(act);
  useLayoutEffect(() => { submit.current = act; });
  useLayoutEffect(() => {
    if (!retry) return;
    if (!valid) { cancelRetry(); return; }
    const timer = window.setInterval(() => {
      const next = retryStep(retry.until - Date.now(), document.hasFocus(), retry.deadline - performance.now());
      if (typeof next === "number") { count(next); return; }
      window.clearInterval(timer);
      if (next === "cancel" || document.hidden) cancelRetry();
      else void submit.current("insert");
    }, 125);
    const hide = () => {
      if (document.hidden) { window.clearInterval(timer); cancelRetry(); }
    };
    document.addEventListener("visibilitychange", hide);
    return () => {
      window.clearInterval(timer);
      document.removeEventListener("visibilitychange", hide);
    };
  }, [retry, valid]);

  if (!held) return null;
  const mac = os === "mac";
  const locked = busy || !!retry || confirming;
  const discard = <button className="hr-discard" onClick={() => confirm(true)}>Discard</button>;
  const keep = <button ref={cancelButton} className="kd-btn" onClick={() => confirm(false)}>Keep draft</button>;
  const remove = <button className="kd-btn hr-delete" onClick={() => void act("discard")}>Confirm discard</button>;
  const copy = <button className="kd-btn hr-copy" onClick={() => void act("copy")}>
    <svg width="17" height="17" viewBox="0 0 20 20" fill="none" stroke="currentColor" strokeWidth="1.65" aria-hidden="true">
      <rect x="7" y="2" width="11" height="12" rx="2" />
      <path d="M7 6H4a2 2 0 0 0-2 2v8a2 2 0 0 0 2 2h8a2 2 0 0 0 2-2v-2" />
    </svg>Copy
  </button>;
  const start = canRetry && <button className="kd-btn kd-btn-primary" disabled={!allowRetry}
    onClick={() => {
      setNotice("");
      count(5);
      arm({ until: Date.now() + retryDelayMs, deadline: performance.now() + retryDelayMs, draft: held });
    }}>
    Start 5-second retry
  </button>;

  return <section className="hr-review" data-platform={os} data-small={pinned} aria-label="Held drafts">
    <div className="hr-card">
      <header className="hr-bar">
        <BrandMarkV3 className="hr-mark" />
        <strong>{appName}</strong>
        {entries.length > 1 && <div className="hr-page">
          <button disabled={locked || index === 0} aria-label="Previous draft"
            onClick={() => { setNotice(""); select(entries[index - 1].id); }}>‹</button>
          <span>{index + 1} / {entries.length}</span>
          <button disabled={locked || index + 1 === entries.length} aria-label="Next draft"
            onClick={() => { setNotice(""); select(entries[index + 1].id); }}>›</button>
        </div>}
        <button className="hr-close" onClick={() => onOpenChange(false)} aria-label="Close draft" disabled={busy}>×</button>
      </header>
      <div className="hr-body">
        <div className="hr-title">
          <WindowsGlyph mac={mac} />
          <h2 tabIndex={-1} ref={heading}>Draft held</h2>
          <p>{explanations[held.reason] || "Review this draft before reusing it."}</p>
        </div>
        {canRetry && <div className="hr-target">
          {os === "linux" ? <span>Original window</span> :
            <svg aria-hidden="true" viewBox="0 0 18 20" fill="none" stroke="currentColor" strokeWidth="1.6" strokeLinejoin="round">
              <path d="M3 2h7l5 5v11H3zM10 2v5h5" />
            </svg>}
          <bdi>{held.targetApp}</bdi>
        </div>}
        {retry ? <p className="hr-countdown" role="status">Return to the original window · {seconds}s</p> :
          <blockquote key={id} className="hr-text" tabIndex={0} aria-label="Draft text" dir="auto">{held.text}</blockquote>}
        {held.transientOnly && <p className="hr-hint">In memory only until you discard this draft or quit.</p>}
        {confirming ? <p className="hr-warning" role="alert">{held.transientOnly
          ? "Discard this draft permanently?" : "Delete this draft and any saved recording? This cannot be undone."}</p> :
          !retry && !busy && <p className="hr-hint">{canRetry
            ? allowRetry ? "After choosing retry, return to the original window." : "Retry is unavailable right now."
            : held.reason === "secure_field" || held.reason === "delivery_unconfirmed"
              ? "Copy puts the text on your system clipboard." : "Original window unavailable. Copy only."}</p>}
        {notice && <p className="hr-hint" role="status">{notice}</p>}
        <footer className="hr-actions" data-confirm={confirming}>
          {busy ? <span role="status">Checking…</span> : retry ?
            <button ref={cancelButton} className="kd-btn" onClick={cancelRetry}>Cancel retry</button>
            : confirming ? mac ? <>{keep}{remove}</> : <>{remove}{keep}</>
            : mac ? <>{discard}{copy}{start}</> : <>{start}{copy}{discard}</>}
        </footer>
      </div>
    </div>
  </section>;
}
