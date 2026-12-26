import { invoke } from "@tauri-apps/api/core";
import { useEffect, useRef, useState } from "react";

type Choice = { token: string; label: string; selected: boolean };
type Menu = { current: string | null; choices: Choice[] };

// Labels stay in the window. Only the opaque choice token returns to Rust.
export function MicrophonePicker({ disabled }: { disabled: boolean }) {
  const [current, setCurrent] = useState<string | null>();
  const [menu, setMenu] = useState<Choice[] | null>(null);
  const [pending, setPending] = useState(false);
  const [notice, setNotice] = useState("");
  const seq = useRef(0);
  const opener = useRef<HTMLButtonElement>(null);
  const select = useRef<HTMLSelectElement>(null);

  useEffect(() => {
    if (disabled) return;
    const id = ++seq.current;
    void invoke<Menu>("microphone_inputs", { list: false }).then(snapshot => {
      if (seq.current === id) setCurrent(snapshot.current);
    }).catch(() => {
      if (seq.current === id) setCurrent(undefined);
    });
    return () => { seq.current++; };
  }, [disabled]);

  useEffect(() => {
    if (disabled) {
      setMenu(null); setNotice(""); setPending(false);
    }
  }, [disabled]);

  useEffect(() => {
    if (menu && !pending) select.current?.focus();
  }, [menu, pending]);

  function close() {
    setMenu(null);
    requestAnimationFrame(() => opener.current?.focus());
  }

  async function refresh() {
    if (disabled || pending) return;
    const id = ++seq.current;
    setPending(true); setNotice("");
    try {
      const next = await invoke<Menu>("microphone_inputs", { list: true });
      if (id !== seq.current) return;
      setCurrent(next.current); setMenu(next.choices);
      if (next.current && !next.choices.some(c => c.selected)) {
        setNotice("The selected input is unavailable. Reconnect it or choose another.");
      } else if (!next.choices.length) {
        setNotice("No separate inputs found. Check the system input.");
      }
    } catch {
      if (id !== seq.current) return;
      // Explicit reset stays available even if the hardware list failed.
      setMenu([]); setNotice("Couldn’t list inputs. Check audio settings or use the system default.");
    } finally {
      if (id === seq.current) setPending(false);
    }
  }

  async function choose(token: string) {
    if (!token || pending || disabled) return;
    const id = ++seq.current;
    setPending(true); setNotice("");
    try {
      const label = await invoke<string | null>("choose_microphone", { token });
      if (id !== seq.current) return;
      setCurrent(label); close();
      setNotice("Input set for practice and dictation until you quit Kaydence.");
    } catch {
      if (id === seq.current) setNotice("Input unchanged. Refresh and choose again.");
    } finally {
      if (id === seq.current) setPending(false);
    }
  }

  const label = current === undefined ? "Choose input" : (current ?? "System default");
  return <div className="ls-source">
    <button type="button" className="ls-link ls-source-name" ref={opener}
      aria-expanded={menu !== null} title={label}
      onClick={() => { if (menu) { close(); setNotice(""); } else void refresh(); }}
      disabled={disabled || pending}>
      <span>{pending ? "Checking input…" : current === undefined ? label : <>Input · {label}</>}</span>
      <svg aria-hidden="true" viewBox="0 0 16 16" width="14" height="14" fill="none"
        stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" strokeLinejoin="round">
        <path d={menu ? "M4 10l4-4 4 4" : "M4 6l4 4 4-4"} />
      </svg>
    </button>
    {menu && <div className="ls-source-menu" onKeyDown={e => {
      if (e.key === "Escape" && !pending) { e.stopPropagation(); close(); setNotice(""); }
    }}>
      <select ref={select} className="kd-select" aria-label="Microphone for this session"
        value={menu.find(c => c.selected)?.token ?? (current === null ? "system" : "")}
        disabled={disabled || pending} onChange={e => void choose(e.target.value)}>
        <option disabled value="">Choose an input</option>
        <option value="system">System default</option>
        {menu.map((c, i) => <option key={c.token} value={c.token}>
          {c.label}{menu.some((peer,j) => i !== j && peer.label === c.label) ? " · " + (i + 1) : ""}
        </option>)}
      </select>
      <button type="button" className="ls-link" disabled={disabled || pending}
        onClick={() => void refresh()}>Refresh inputs</button>
      <span>For practice and dictation until you quit. Your system settings stay the same.</span>
    </div>}
    {notice && <span role="status">{notice}</span>}
  </div>;
}
