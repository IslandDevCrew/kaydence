import { useEffect, useState } from "react";
import { isTauriRuntime, type HistorySession } from "../types/ipc";
import {
  listAppCleanupRules, setAppCleanupRule, type AppCleanupRule, type AppDial, type CleanupTarget,
} from "../types/appCleanup";

const modes = [[null, "Default"], ["raw", "Raw"], ["light", "Light"]] as const;

export function AppCleanup({ sessions }: { sessions: HistorySession[] }): JSX.Element {
  const [rules, setRules] = useState<AppCleanupRule[] | null>(null);
  const [selected, setSelected] = useState("");
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState("");

  useEffect(() => {
    let active = true;
    void listAppCleanupRules().then(rows => {
      if (active) setRules(rows);
    }).catch(() => {
      if (active) setMessage("Could not read app preferences. Reopen Settings to try again.");
    });
    return () => { active = false; };
  }, []);

  const targets = new Map<string, CleanupTarget>();
  for (const session of sessions) {
    const app = session.target_app;
    if (app?.id && app.id !== "unknown" && app.name && session.held_reason !== "secure_field") {
      targets.set(app.id, app);
    }
  }
  for (const rule of rules ?? []) targets.set(rule.app.id, rule.app);
  const target = targets.get(selected) ?? [...targets.values()][0];
  const activeDial = rules?.find(rule => rule.app.id === target?.id)?.dial ?? null;

  async function choose(app: CleanupTarget, dial: AppDial | null) {
    if (busy || !rules || dial === activeDial) return;
    setBusy(true);
    setMessage("");
    try {
      setRules(await setAppCleanupRule(app, dial));
      setSelected(app.id);
      setMessage(dial ? "Applies on the next dictation." : "Preference removed. This app follows Default.");
    } catch {
      setMessage("Could not save the preference. Try again.");
    } finally {
      setBusy(false);
    }
  }

  return (
    <section className="kd-card" aria-label="Cleanup by app" style={{ display: "grid", gap: 8, minWidth: 0 }}>
      <div className="kd-eyebrow">Cleanup by app</div>
      {rules && target ? (
        <>
          <select className="kd-select" aria-label="App for cleanup" value={target.id} disabled={busy}
            onChange={event => { setSelected(event.target.value); setMessage(""); }}>
            {[...targets.values()].map(app => (
              <option key={app.id} value={app.id}>{app.name} · {app.id}</option>
            ))}
          </select>
          <div role="group" aria-label="Cleanup preference" className="kd-mini-seg"
            style={{ gridTemplateColumns: "repeat(3, 1fr)" }}>
            {modes.map(([dial, label]) => (
              <button type="button" key={label} aria-pressed={activeDial === dial} disabled={busy}
                onClick={() => void choose(target, dial)}>{label}</button>
            ))}
          </div>
        </>
      ) : null}
      <div role="status" style={{ fontSize: "var(--text-xs)", color: "var(--muted)" }}>
        {message || (rules === null ? "Loading preferences…" : target
          ? "Default removes the preference. Only the app name and identifier are saved with your choice."
          : "Dictate in an app to make it available here.")}
        {!isTauriRuntime() && " Preview changes last until reload."}
      </div>
    </section>
  );
}
