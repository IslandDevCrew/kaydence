import { useEffect, useRef, useState } from "react";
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
    summary: "Check clean working tree and recent commits",
    command: "git status --short && git log -n 3 --oneline",
    host: "this-machine",
  },
  {
    id: "t1",
    label: "Tier 1 · Reversible Edit",
    summary: "Run cargo fmt check on workspace",
    command: "cargo fmt --all && cargo test --workspace --lib",
    host: "this-machine",
  },
  {
    id: "t2",
    label: "Tier 2 · External Egress",
    summary: "Post verified benchmark summary to PR 58",
    command:
      'gh pr comment 58 --body "All three OS release lanes verified under budget."',
    host: "linux-box",
  },
  {
    id: "t3",
    label: "Tier 3 · Destructive Hold",
    summary: "Force-push rewritten branch history",
    command: "git push --force origin main",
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
      return { label: "Tier 0 · Read-Only (No Modal Fatigue)", cls: "kd-badge kd-badge-good" };
    case "tier1_reversible":
      return { label: "Tier 1 · Reversible Local Edit", cls: "kd-badge kd-badge-agent" };
    case "tier2_mutate":
      return { label: "Tier 2 · Mutate / External Egress", cls: "kd-badge kd-badge-held" };
    case "tier3_destructive":
      return { label: "Tier 3 · Destructive (0.8s Hold Required)", cls: "kd-badge kd-badge-danger" };
    case "forbidden":
      return { label: "Hard-Forbidden by Rust Policy", cls: "kd-badge kd-badge-danger" };
  }
}

export interface ConductorGateViewProps {
  auditLog: ConductorAuditEntry[];
  hotkeyDisplay: string;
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
  hotkeyDisplay,
  onEvaluate,
  onRecordDecision,
}: ConductorGateViewProps): JSX.Element {
  const [summary, setSummary] = useState(PRESETS[2].summary);
  const [rawCommand, setRawCommand] = useState(PRESETS[2].command);
  const [targetHost, setTargetHost] = useState(PRESETS[2].host);
  const [evaluation, setEvaluation] = useState<ConductorProposalEvaluation | null>(null);
  const [armed, setArmed] = useState(false);
  const [editing, setEditing] = useState(false);
  const [statusNote, setStatusNote] = useState<string | null>(null);
  const [holdPercent, setHoldPercent] = useState(0);
  const holdTimerRef = useRef<number | null>(null);
  const holdDoneRef = useRef(false);

  useEffect(() => {
    let active = true;
    setArmed(false);
    setHoldPercent(0);
    void onEvaluate(summary, rawCommand, targetHost).then((res) => {
      if (!active) return;
      setEvaluation(res);
      if (res.armingDelayMs <= 0 || res.tier === "tier0_read") {
        setArmed(true);
      } else {
        window.setTimeout(() => {
          if (active) setArmed(true);
        }, res.armingDelayMs);
      }
    });
    return () => {
      active = false;
    };
  }, [summary, rawCommand, targetHost, onEvaluate]);

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      const tag = ((e.target as HTMLElement | null)?.tagName ?? "").toLowerCase();
      if (tag === "input" || tag === "textarea" || tag === "select") return;
      if (e.key === "e" || e.key === "E") {
        e.preventDefault();
        setEditing((v) => !v);
      } else if (e.key === "Escape" && evaluation) {
        e.preventDefault();
        void handleDecision(false, "Cancelled via Esc key");
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  });

  async function handleDecision(approved: boolean, noteText: string): Promise<void> {
    if (!evaluation || evaluation.tier === "forbidden") return;
    await onRecordDecision({
      proposalId: evaluation.proposalId,
      canonicalHash: evaluation.canonicalHash,
      tier: evaluation.tier,
      approved,
      summary: `${rawCommand} (${noteText})`,
      targetHost: evaluation.targetHost,
    });
    setStatusNote(noteText);
  }

  function startHoldConfirm(): void {
    if (!armed || !evaluation || evaluation.tier !== "tier3_destructive") return;
    holdDoneRef.current = false;
    setHoldPercent(0);
    const holdMs = Math.max(600, evaluation.holdDurationMs || 800);
    const stepMs = 50;
    const stepPct = (stepMs / holdMs) * 100;
    holdTimerRef.current = window.setInterval(() => {
      setHoldPercent((prev) => {
        const next = prev + stepPct;
        if (next >= 100) {
          if (holdTimerRef.current !== null) {
            window.clearInterval(holdTimerRef.current);
            holdTimerRef.current = null;
          }
          holdDoneRef.current = true;
          void handleDecision(true, "Confirmed via 0.8s physical hold");
          return 100;
        }
        return next;
      });
    }, stepMs);
  }

  function cancelHoldConfirm(): void {
    if (holdTimerRef.current !== null) {
      window.clearInterval(holdTimerRef.current);
      holdTimerRef.current = null;
      if (!holdDoneRef.current) {
        setHoldPercent(0);
        setStatusNote("Quick tap rejected — hold continuously for 0.8 s to confirm Tier 3.");
      }
    }
  }

  const badge = evaluation ? tierBadge(evaluation.tier) : null;

  return (
    <div style={{ display: "flex", flexDirection: "column", gap: "12px" }}>
      <header className="kd-view-head">
        <div>
          <div className="kd-eyebrow">ADR-0027 · Zero-Voice-Confirm Agent Layer</div>
          <h1>Conductor Confirm Gate</h1>
          <p>
            4-tier blast-radius classification with 500 ms anti-clickjacking arming, JCS canonical
            hash binding, PTT hotkey decoupling, and tamper-evident local JSONL audit receipts.
          </p>
        </div>
        <div style={{ display: "flex", gap: "4px", flexWrap: "wrap" }}>
          {PRESETS.map((preset) => (
            <button
              key={preset.id}
              type="button"
              className="kd-btn"
              onClick={() => {
                setSummary(preset.summary);
                setRawCommand(preset.command);
                setTargetHost(preset.host);
                setEditing(false);
                setStatusNote(null);
              }}
            >
              {preset.label}
            </button>
          ))}
        </div>
      </header>

      <div className="kd-two-col">
        <section
          className="kd-card kd-gate-card"
          data-tier={evaluation?.tier ?? "tier2_mutate"}
          aria-label="Active Conductor Confirm Gate"
        >
          <div className="kd-gate-stripe" />
          <div className="kd-gate-inner">
            <div
              style={{
                display: "flex",
                justifyContent: "space-between",
                alignItems: "center",
                gap: "8px",
                flexWrap: "wrap",
              }}
            >
              {badge ? <span className={badge.cls}>{badge.label}</span> : null}
              <span className="kd-badge">
                Host: {targetHost} · {evaluation?.canonicalHash ?? "hashing…"}
              </span>
            </div>

            <div>
              <div style={{ fontSize: "var(--text-md)", fontWeight: 650 }}>“{summary}”</div>
              <div style={{ fontSize: "var(--text-xs)", color: "var(--muted)", marginTop: "3px" }}>
                {evaluation?.rationale}
              </div>
            </div>

            {editing ? (
              <div style={{ display: "flex", flexDirection: "column", gap: "6px" }}>
                <label style={{ fontSize: "var(--text-xs)", fontWeight: 600 }}>
                  Target Host
                  <select
                    className="kd-select"
                    value={targetHost}
                    onChange={(e) => setTargetHost(e.target.value)}
                  >
                    <option value="this-machine">this-machine (local)</option>
                    <option value="linux-box">linux-box (Noise_XX fleet)</option>
                    <option value="win-nuc">win-nuc (Noise_XX fleet)</option>
                  </select>
                </label>
                <label style={{ fontSize: "var(--text-xs)", fontWeight: 600 }}>
                  Verbatim Command (recomputes canonical hash on edit)
                  <textarea
                    className="kd-textarea"
                    value={rawCommand}
                    onChange={(e) => setRawCommand(e.target.value)}
                  />
                </label>
              </div>
            ) : (
              <div>
                <div
                  className="kd-mono"
                  style={{
                    fontSize: "var(--text-2xs)",
                    color: "var(--muted)",
                    marginBottom: "4px",
                  }}
                >
                  Verbatim canonical command (BiDi/ANSI stripped · never truncated):
                </div>
                <pre className="kd-code-box">{rawCommand}</pre>
              </div>
            )}

            <div className="kd-arm-track" aria-label="Anti-clickjacking 500 ms arming bar">
              <div
                className="kd-arm-fill"
                style={{ width: armed ? "100%" : "18%" }}
              />
            </div>

            <div style={{ display: "flex", gap: "7px", flexWrap: "wrap", alignItems: "center" }}>
              {evaluation?.tier === "forbidden" ? (
                <span className="kd-badge kd-badge-danger">
                  Blocked in Rust policy — structurally unapprovable
                </span>
              ) : evaluation?.tier === "tier3_destructive" ? (
                <button
                  type="button"
                  className="kd-hold-btn"
                  disabled={!armed}
                  onPointerDown={startHoldConfirm}
                  onPointerUp={cancelHoldConfirm}
                  onPointerLeave={cancelHoldConfirm}
                >
                  <div className="kd-hold-fill" style={{ width: `${holdPercent}%` }} />
                  <span>
                    {armed ? "Hold 0.8 s to Confirm Destructive" : "Arming… 500 ms"}
                  </span>
                </button>
              ) : (
                <button
                  type="button"
                  className="kd-btn kd-btn-agent"
                  disabled={!armed}
                  onClick={() =>
                    void handleDecision(
                      true,
                      evaluation?.tier === "tier0_read"
                        ? "Logged quiet read"
                        : "Confirmed via physical chord",
                    )
                  }
                >
                  {armed
                    ? evaluation?.tier === "tier0_read"
                      ? "Run Quiet Read"
                      : "⌘⇧↵ Confirm Action"
                    : "Arming… 500 ms"}
                </button>
              )}

              <button
                type="button"
                className="kd-btn"
                onClick={() => setEditing((v) => !v)}
              >
                {editing ? "Done Editing (E)" : "E Edit Command"}
              </button>

              <button
                type="button"
                className="kd-btn"
                onClick={() =>
                  setStatusNote(
                    `Holding ${hotkeyDisplay} enters Voice Revision mode — dictation PTT key NEVER confirms execution!`,
                  )
                }
              >
                Hold {hotkeyDisplay}: Revise by voice
              </button>

              {evaluation?.tier !== "forbidden" ? (
                <button
                  type="button"
                  className="kd-btn"
                  style={{ marginLeft: "auto" }}
                  onClick={() => void handleDecision(false, "Cancelled by operator")}
                >
                  Esc Cancel
                </button>
              ) : null}
            </div>

            <div
              className="kd-mono"
              style={{
                fontSize: "var(--text-2xs)",
                color: statusNote ? "var(--accent-ink)" : "var(--muted)",
              }}
            >
              {statusNote ??
                "voiceConfirmAllowed: false · Spoken “yes” is ignored · Spoken “cancel” or Esc aborts immediately."}
            </div>
          </div>
        </section>

        <section className="kd-card" aria-label="Hash-chained Conductor audit log">
          <div
            style={{
              display: "flex",
              justifyContent: "space-between",
              alignItems: "center",
              marginBottom: "8px",
            }}
          >
            <span className="kd-eyebrow">Hash-Chained Audit Trail (JSONL)</span>
            <span className="kd-badge kd-badge-good">{auditLog.length} entries</span>
          </div>

          <div style={{ display: "flex", flexDirection: "column", gap: "6px" }}>
            {auditLog
              .slice()
              .reverse()
              .slice(0, 5)
              .map((entry) => (
                <div
                  key={`${entry.seq}-${entry.entryHash}`}
                  style={{
                    padding: "8px 9px",
                    borderRadius: "var(--radius-ctrl)",
                    background: "var(--bg-elev)",
                    border: "1px solid var(--line)",
                    fontSize: "var(--text-2xs)",
                  }}
                >
                  <div
                    style={{
                      display: "flex",
                      justifyContent: "space-between",
                      gap: "6px",
                      marginBottom: "3px",
                    }}
                  >
                    <strong className="kd-mono">
                      seq {entry.seq} · {entry.tier} · {entry.targetHost}
                    </strong>
                    <span
                      className={
                        entry.approved ? "kd-badge kd-badge-good" : "kd-badge kd-badge-shield"
                      }
                    >
                      {entry.approved ? "APPROVED" : "ABORTED"}
                    </span>
                  </div>
                  <div className="kd-mono" style={{ color: "var(--ink)", wordBreak: "break-word" }}>
                    {entry.summary}
                  </div>
                  <div className="kd-mono" style={{ color: "var(--muted)", marginTop: "2px" }}>
                    prev:{entry.prevHash.slice(0, 12)} → chain:{entry.entryHash.slice(0, 12)}
                  </div>
                </div>
              ))}
          </div>
        </section>
      </div>
    </div>
  );
}
