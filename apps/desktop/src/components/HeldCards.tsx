import { useEffect, useRef, useState } from "react";
import type { HeldUtteranceDto } from "../types/ipc";

interface Props {
  entries: HeldUtteranceDto[];
  allowRetry: boolean;
  onRecover: (id: string, action: "copy" | "insert") => Promise<void>;
  onDiscard: (id: string) => void;
}

// Clicking Retry focuses this window. Give the user time to return to the
// named editor. Rust rechecks the original window and secure field before typing.
export function HeldCards({ entries, allowRetry, onRecover, onDiscard }: Props): JSX.Element {
  const [retry, setRetry] = useState<{ id: string; until: number } | null>(null);
  const [count, setCount] = useState(5);
  const [sending, setSending] = useState(false);
  const [notice, setNotice] = useState("");
  const recover = useRef(onRecover);
  recover.current = onRecover;
  const active = allowRetry && entries.some(entry => entry.id === retry?.id && !!entry.targetApp);
  useEffect(() => {
    if (!retry) return;
    if (!active) { setRetry(null); return; }
    const cancel = () => { setRetry(null); setNotice("Retry cancelled."); };
    const onKey = (event: KeyboardEvent) => { if (event.key === "Escape") cancel(); };
    const timer = window.setInterval(() => {
      const remaining = retry.until - Date.now();
      if (remaining > 0 && remaining <= 5000) {
        setCount(Math.ceil(remaining / 1000));
        return;
      }
      window.clearInterval(timer);
      setRetry(null);
      // A suspended or backgrounded WebView must not inject minutes later.
      if (remaining < -1500 || remaining > 0 || document.hasFocus()) {
        setNotice("Retry cancelled. Switch to the original window during the countdown.");
        return;
      }
      setSending(true);
      void recover.current(retry.id, "insert").finally(() => setSending(false));
    }, 125);
    window.addEventListener("keydown", onKey);
    return () => { window.clearInterval(timer); window.removeEventListener("keydown", onKey); };
  }, [retry, active]);

  return <>
    {entries.map(held => (
      <section key={held.id} className="kd-held-drawer" aria-label="Held dictation">
        <div className="ls-held-text">
          <strong>{held.transientOnly ? "Held in memory" : "Held"} · {held.reason === "delivery_unconfirmed" ? "Check for partial text before copying" : (held.targetApp || "Original window unavailable · Copy only")}</strong>
          <div className="kd-truncate">{held.text}</div>
        </div>
        {retry?.id === held.id ? <>
          <span role="status">Focus the original {held.targetApp} window · {count}s</span>
          <button className="kd-btn" onClick={() => setRetry(null)}>Cancel retry</button>
        </> : <>
          {held.targetApp && <button className="kd-btn" disabled={!!retry || sending || !allowRetry}
            onClick={() => { setNotice(""); setCount(5); setRetry({ id: held.id, until: Date.now() + 5000 }); }}>
            Retry in 5s
          </button>}
          <button className="kd-btn" disabled={!!retry || sending} onClick={() => void onRecover(held.id, "copy")}>Copy</button>
          <button className="kd-btn" disabled={!!retry || sending} onClick={() => onDiscard(held.id)}>Discard</button>
        </>}
      </section>
    ))}
    {entries.length > 0 && notice && <p className="ls-quiet" role="status">{notice}</p>}
  </>;
}
