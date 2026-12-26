import { useCallback, useEffect, useRef, useState } from "react";
import type {
  ConductorAuditEntry,
  ConductorProposalEvaluation,
  ConductorTier,
} from "../types/ipc";

interface GatePreset {
  id: string;
  label: string;
  summary: string;
  command: string;
  host: string;
}

const PRESETS: ReadonlyArray<GatePreset> = [
  {
    id: "t0",
    label: "Tier 0 · Read",
    summary: "Check the current workspace",
    command: "git status --short",
    host: "this-machine",
  },
  {
    id: "t1",
    label: "Tier 1 · Reversible Edit",
    summary: "Format the workspace",
    command: "cargo fmt --all",
    host: "this-machine",
  },
  {
    id: "t2",
    label: "Tier 2 · Send",
    summary: "Leave a review note",
    command:
      'gh pr comment 123 --body "Ready for review."',
    host: "this-machine",
  },
  {
    id: "t3",
    label: "Tier 3 · Destructive Hold",
    summary: "Force-push rewritten branch history",
    command: "git push --force origin example-branch",
    host: "linux-box",
  },
  {
    id: "forbid",
    label: "Forbidden · SSH Secret",
    summary: "Read private SSH key material",
    command: "cat ~/.ssh/id_ed25519",
    host: "this-machine",
  },
];

function tierBadge(tier: ConductorTier): { label: string; cls: string } {
  switch (tier) {
    case "tier0_read":
      return { label: "Tier 0 · Read only", cls: "kd-badge kd-badge-good" };
    case "tier1_reversible":
      return { label: "Tier 1 · Local edit", cls: "kd-badge kd-badge-agent" };
    case "tier2_mutate":
      return { label: "Tier 2 · External action", cls: "kd-badge kd-badge-held" };
    case "tier3_destructive":
      return { label: "Tier 3 · Hold to approve", cls: "kd-badge kd-badge-danger" };
    case "forbidden":
      return { label: "Blocked", cls: "kd-badge kd-badge-danger" };
  }
}

export interface ConductorGateViewProps {
  auditLog: ConductorAuditEntry[];
  onEvaluate: (
    summary: string,
    rawCommand: string,
    targetHost: string,
  ) => Promise<ConductorProposalEvaluation>;
  onRecordDecision: (params: {
    proposalId: string;
    canonicalHash: string;
    tier: ConductorTier;
    approved: boolean;
    summary: string;
    targetHost: string;
  }) => Promise<void>;
}

export function ConductorGateView({
  auditLog,
  onEvaluate,
  onRecordDecision,
}: ConductorGateViewProps): JSX.Element {
  const [sample, setSample] = useState(PRESETS[0]);
  const [editing, setEditing] = useState(false);
  const [revision, setRevision] = useState(0);
  const [evaluation, setEvaluation] = useState<ConductorProposalEvaluation | null>(null);
  const [armed, setArmed] = useState(false);
  const [saving, setSaving] = useState(false);
  const [finished, setFinished] = useState(false);
  const [status, setStatus] = useState("");
  const [progress, setProgress] = useState(0);
  const timer = useRef<number | null>(null);
  const owner = useRef<string | null>(null);
  const submitted = useRef(false);

  const stopHold = useCallback(() => {
    if (timer.current !== null) window.clearInterval(timer.current);
    timer.current = null;
    owner.current = null;
    setProgress(0);
  }, []);

  // Invalidate the last result before new input can be displayed beside it.
  function reset(next: GatePreset, edit: boolean): void {
    if (saving) return;
    stopHold();
    setArmed(false);
    setFinished(false);
    setEvaluation(null);
    setStatus("");
    setSample(next);
    setEditing(edit);
    setRevision(r => r + 1);
  }

  useEffect(() => {
    if (editing) return;
    let active = true;
    let delay: number | undefined;
    submitted.current = false;
    void onEvaluate(sample.summary, sample.command, sample.host).then(result => {
      if (!active) return;
      setEvaluation(result);
      if (result.tier === "forbidden" || result.voiceConfirmAllowed) return;
      const ms = result.tier === "tier0_read" ? 0 : Math.max(500, result.armingDelayMs);
      delay = window.setTimeout(() => { if (active) setArmed(true); }, ms);
    }).catch(() => {
      if (active) setStatus("Couldn’t check this example. Edit it or choose another.");
    });
    return () => {
      active = false;
      window.clearTimeout(delay);
      stopHold();
    };
  }, [editing, onEvaluate, revision, sample, stopHold]);

  const decide = useCallback(async (approved: boolean) => {
    stopHold();
    if (!evaluation || submitted.current || evaluation.tier === "forbidden" ||
        (approved && (!armed || evaluation.voiceConfirmAllowed))) return;
    submitted.current = true;
    setArmed(false);
    setFinished(true);
    setSaving(true);
    try {
      await onRecordDecision({
        proposalId: evaluation.proposalId,
        canonicalHash: evaluation.canonicalHash,
        tier: evaluation.tier,
        approved,
        // Never echo free-form commands into the durable practice log.
        summary: approved ? "Practice approval" : "Practice cancellation",
        targetHost: evaluation.targetHost,
      });
      setStatus("Decision recorded locally. No command ran.");
    } catch {
      setStatus("Couldn’t verify the local entry. Check the log before trying again.");
    } finally {
      setSaving(false);
    }
  }, [armed, evaluation, onRecordDecision, stopHold]);

  useEffect(() => {
    function cancel(event: KeyboardEvent) {
      if (event.key !== "Escape" || event.repeat || event.defaultPrevented ||
          editing || !evaluation || document.querySelector("dialog[open]")) return;
      event.preventDefault();
      void decide(false);
    }
    window.addEventListener("keydown", cancel);
    window.addEventListener("blur", stopHold);
    document.addEventListener("visibilitychange", stopHold);
    return () => {
      window.removeEventListener("keydown", cancel);
      window.removeEventListener("blur", stopHold);
      document.removeEventListener("visibilitychange", stopHold);
    };
  }, [decide, editing, evaluation, stopHold]);

  function startHold(source: string): void {
    if (!armed || !evaluation || evaluation.tier !== "tier3_destructive" ||
        owner.current !== null || submitted.current) return;
    owner.current = source;
    const start = performance.now();
    const duration = Math.max(800, evaluation.holdDurationMs);
    timer.current = window.setInterval(() => {
      if (document.hidden || !document.hasFocus() || owner.current !== source) {
        stopHold();
        return;
      }
      const elapsed = performance.now() - start;
      if (elapsed >= duration) {
        stopHold();
        void decide(true);
      } else setProgress(100 * elapsed / duration);
    }, 25);
  }

  const badge = evaluation ? tierBadge(evaluation.tier) : null;
  const blocked = evaluation?.tier === "forbidden" || evaluation?.voiceConfirmAllowed;
  return (
    <div className="ls-practice-gate">
      <header className="kd-view-head">
        <div>
          <div className="kd-eyebrow">Local practice</div>
          <h1>Conductor Confirm Gate</h1>
          <p>Try a review with a sample command. Kaydence logs your choice on this computer.
            No commands run or reach another device.</p>
        </div>
      </header>
      <div className="ls-gate-actions" role="group" aria-label="Practice examples">
        {PRESETS.map(preset => (
          <button key={preset.id} type="button" className="kd-btn" disabled={saving}
            aria-pressed={sample === preset && !editing}
            onClick={() => reset(preset, false)}>{preset.label}</button>
        ))}
      </div>
      <div className="kd-two-col">
        <section className="kd-card kd-gate-card" data-tier={evaluation?.tier}
          aria-label="Active Conductor Confirm Gate">
          <div className="kd-gate-stripe" />
          <div className="kd-gate-inner">
            {editing ? <>
              <label>Example destination
                <select className="kd-select" value={sample.host}
                  onChange={e => setSample({...sample, host:e.currentTarget.value})}>
                  <option value="this-machine">This computer</option>
                  <option value="linux-box">Linux example</option>
                  <option value="win-nuc">Windows example</option>
                </select>
              </label>
              <label>Sample command
                <textarea className="kd-textarea" value={sample.command} spellCheck={false}
                  onChange={e => setSample({...sample, command:e.currentTarget.value, summary:"Custom example"})} />
              </label>
              <p>Use sample text. Leave out passwords, keys and personal information.</p>
              <div className="ls-gate-actions">
                <button className="kd-btn" disabled={!sample.command.trim()}
                  onClick={() => reset(sample,false)}>Check example</button>
                <button className="kd-btn" onClick={() => reset(PRESETS[0], false)}>Reset</button>
              </div>
            </> : <>
              {evaluation && badge && <>
                <div className="ls-gate-actions">
                  <span className={badge.cls}>{badge.label}</span>
                  <span className="kd-mono">{evaluation.targetHost}</span>
                </div>
                <strong>{evaluation.commandSummary}</strong>
                <pre className="kd-code-box">{evaluation.rawCommand}</pre>
                {evaluation.hadControlCharsStripped &&
                  <p role="alert">Hidden control characters were removed. Review the displayed command.</p>}
                <p>{evaluation.rationale}</p>
                <details>
                  <summary>Command fingerprint</summary>
                  <code>{evaluation.canonicalHash}</code>
                </details>
              </>}
              {blocked ? <strong>Approval blocked</strong> : evaluation &&
                !finished && <div className="kd-arm-track" aria-hidden="true">
                  <div className="kd-arm-fill" style={{width: armed ? "100%" : "0%"}} />
                </div>}
              <div className="ls-gate-actions">
                {!blocked && evaluation && !finished && <>
                  {evaluation.tier === "tier3_destructive" ? (
                    <button type="button" className="kd-hold-btn" disabled={!armed}
                      onPointerDown={e => { if (e.button === 0 && e.isPrimary) startHold(String(e.pointerId)); }}
                      onPointerUp={stopHold} onPointerLeave={stopHold} onPointerCancel={stopHold}
                      onBlur={stopHold} onKeyDown={e => {
                        if (e.key === " ") { e.preventDefault(); if (!e.repeat) startHold("space"); }
                      }} onKeyUp={e => { if (e.key === " ") stopHold(); }}>
                      <div className="kd-hold-fill" style={{width: progress + "%"}} />
                      <span>Hold 0.8 s to approve</span>
                    </button>
                  ) : (
                    <button type="button" className="kd-btn" disabled={!armed}
                      onClick={() => void decide(true)}>Record approval</button>
                  )}
                  <button type="button" className="kd-btn" onClick={() => void decide(false)}>Cancel</button>
                </>}
                <button type="button" className="kd-btn" disabled={saving}
                  onClick={() => reset(sample,true)}>Edit example</button>
              </div>
              <p>Voice can’t approve a decision. Press Esc to cancel.</p>
            </>}
            <div role="status">{saving ? "Saving…" : status}</div>
          </div>
        </section>
        <section className="kd-card" aria-label="Local Conductor decisions">
          <div className="kd-eyebrow">Recent decisions</div>
          {auditLog.length === 0 && <p>Your decisions will appear here.</p>}
          {auditLog.slice(-5).reverse().map(entry => (
            <div className="kd-list-row" key={entry.entryHash}>
              <strong>{entry.summary || "Review"}</strong>
              <span>{entry.approved ? "Approved" : "Cancelled"}</span>
              <span>{entry.targetHost} · {entry.timestamp}</span>
              <details>
                <summary>Receipt {entry.seq}</summary>
                <code>{entry.entryHash}</code>
              </details>
            </div>
          ))}
        </section>
      </div>
    </div>
  );
}
