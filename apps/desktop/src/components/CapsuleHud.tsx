import { useEffect, useState } from "react";
import { BrandGlyphMonoV3, UiIcon } from "./BrandMark";
import type {
  CapsuleStateKind,
  CapsuleStateSnapshot,
  HeldUtteranceDto,
  NavSection,
} from "../types/ipc";

const SIM_STATES: ReadonlyArray<{ id: CapsuleStateKind; label: string }> = [
  { id: "idle", label: "Idle" },
  { id: "arming", label: "Arming" },
  { id: "listening", label: "Listening" },
  { id: "processing", label: "Processing" },
  { id: "delivered", label: "Delivered" },
  { id: "held", label: "Held" },
  { id: "refused", label: "Refused" },
  { id: "permission_needed", label: "Permission" },
  { id: "error", label: "Error" },
  { id: "model_loading", label: "Loading" },
];

export interface CapsuleHudProps {
  capsule: CapsuleStateSnapshot;
  hotkeyLabel: string;
  latestHeld: HeldUtteranceDto | null;
  onSimulateState: (kind: CapsuleStateKind) => void;
  onRecoverHeld: (id: string, copyOnly: boolean) => void;
  onDiscardHeld: (id: string) => void;
  onKeepRefused: () => void;
  onDiscardRefused: () => void;
  onNavigate: (section: NavSection) => void;
}

export function CapsuleHud({
  capsule,
  hotkeyLabel,
  latestHeld,
  onSimulateState,
  onRecoverHeld,
  onDiscardHeld,
  onKeepRefused,
  onDiscardRefused,
  onNavigate,
}: CapsuleHudProps): JSX.Element {
  const [simOpen, setSimOpen] = useState(false);
  const [tick, setTick] = useState(0);
  const [copyFeedback, setCopyFeedback] = useState(false);

  useEffect(() => {
    if (capsule.state !== "listening" && capsule.state !== "refused") return undefined;
    const handle = window.setInterval(() => setTick((n) => n + 1), 140);
    return () => window.clearInterval(handle);
  }, [capsule.state]);

  useEffect(() => {
    setCopyFeedback(false);
  }, [capsule.state, capsule.utteranceId]);

  const rmsBase = Math.max(0.14, Math.min(1, capsule.rms ?? 0.52));
  const heldId = capsule.utteranceId ?? latestHeld?.id ?? "held_preview";
  const heldText =
    capsule.text ??
    latestHeld?.text ??
    "Run cargo test across the workspace before tagging the release candidate.";
  const remainingSec = capsule.expiresAtMs
    ? Math.max(0, Math.ceil((capsule.expiresAtMs - Date.now()) / 1000))
    : 15;

  return (
    <header className="kd-capsule-dock" aria-label="Live dictation capsule HUD">
      <div className="kd-capsule-row">
        <div
          className="kd-capsule-pill"
          data-state={capsule.state}
          role="status"
          aria-live="polite"
        >
          {capsule.state === "idle" && (
            <>
              <span style={{ color: "var(--muted)", display: "inline-flex" }}>
                <BrandGlyphMonoV3 size={16} />
              </span>
              <span style={{ fontSize: "var(--text-xs)", color: "var(--muted)" }}>
                Capsule ready · Hold <strong style={{ color: "var(--ink)" }}>{hotkeyLabel}</strong>{" "}
                anywhere (non-focus-stealing)
              </span>
              {latestHeld ? (
                <button
                  type="button"
                  className="kd-btn"
                  style={{ marginLeft: "auto", minHeight: "24px" }}
                  onClick={() => onSimulateState("held")}
                >
                  1 Held waiting
                </button>
              ) : (
                <span className="kd-badge kd-badge-good" style={{ marginLeft: "auto" }}>
                  Local · 0 egress
                </span>
              )}
            </>
          )}

          {capsule.state === "arming" && (
            <>
              <span style={{ color: "var(--accent)", display: "inline-flex" }}>
                <BrandGlyphMonoV3 size={16} />
              </span>
              <strong style={{ fontSize: "var(--text-xs)" }}>Opening microphone…</strong>
              <span className="kd-badge" style={{ marginLeft: "auto" }}>
                &lt; 50 ms budget
              </span>
            </>
          )}

          {capsule.state === "listening" && (
            <>
              <span style={{ color: "var(--accent)", display: "inline-flex" }}>
                <BrandGlyphMonoV3 size={16} />
              </span>
              <strong style={{ fontSize: "var(--text-xs)", color: "var(--accent-ink)" }}>
                Listening
              </strong>
              <span className="kd-wave-meter" aria-label="Live acoustic level">
                {Array.from({ length: 16 }, (_, idx) => {
                  const wave = Math.abs(Math.sin(tick * 0.48 + idx * 0.55));
                  const h = Math.max(4, Math.round(4 + wave * 15 * rmsBase));
                  return <i key={idx} style={{ height: `${h}px` }} />;
                })}
              </span>
              <span className="kd-mono" style={{ fontSize: "var(--text-xs)", marginLeft: "auto" }}>
                0:{String(2 + Math.floor(tick / 7)).padStart(2, "0")}
              </span>
            </>
          )}

          {capsule.state === "processing" && (
            <>
              <span style={{ color: "var(--accent)", display: "inline-flex" }}>
                <BrandGlyphMonoV3 size={16} />
              </span>
              <span style={{ fontSize: "var(--text-xs)", fontWeight: 600 }}>
                Transcribing locally + Span-CRF (&lt;50 ms)…
              </span>
              <span className="kd-shimmer" aria-hidden="true">
                <span />
              </span>
            </>
          )}

          {capsule.state === "delivered" && (
            <>
              <span
                aria-hidden="true"
                style={{
                  width: "3px",
                  height: "18px",
                  background: "var(--cursor-gold)",
                  borderRadius: "1px",
                  flex: "none",
                }}
              />
              <span className="kd-truncate" style={{ fontSize: "var(--text-xs)", fontWeight: 600 }}>
                {capsule.text ?? "Delivered cleanly to focused editor."}
              </span>
              <span className="kd-badge kd-badge-good" style={{ marginLeft: "auto" }}>
                Committed · {capsule.latencyMs ?? 46} ms
              </span>
            </>
          )}

          {capsule.state === "held" && (
            <>
              <span className="kd-badge kd-badge-held">
                Held · {capsule.reason?.replaceAll("_", " ") ?? "focus changed"}
              </span>
              <span className="kd-truncate" style={{ fontSize: "var(--text-xs)", fontWeight: 500 }}>
                “{heldText}”
              </span>
              <div style={{ display: "flex", gap: "5px", marginLeft: "auto" }}>
                <button
                  type="button"
                  className="kd-btn kd-btn-primary"
                  style={{ minHeight: "25px" }}
                  onClick={() => onRecoverHeld(heldId, false)}
                >
                  Paste here
                </button>
                <button
                  type="button"
                  className="kd-btn"
                  style={{ minHeight: "25px" }}
                  onClick={() => {
                    onRecoverHeld(heldId, true);
                    setCopyFeedback(true);
                  }}
                >
                  {copyFeedback ? "Copied ✓" : "Copy"}
                </button>
                <button
                  type="button"
                  className="kd-btn"
                  style={{ minHeight: "25px" }}
                  onClick={() => onDiscardHeld(heldId)}
                >
                  Discard
                </button>
              </div>
            </>
          )}

          {capsule.state === "refused" && (
            <>
              <span style={{ color: "var(--shield-ink)", display: "inline-flex" }}>
                <UiIcon name="lock" />
              </span>
              <span
                style={{
                  fontSize: "var(--text-xs)",
                  fontWeight: 650,
                  color: "var(--shield-ink)",
                }}
              >
                Password field · nothing typed ({remainingSec}s transient hold, 0 disk bytes)
              </span>
              <div style={{ display: "flex", gap: "5px", marginLeft: "auto" }}>
                <button
                  type="button"
                  className="kd-btn kd-btn-shield"
                  style={{ minHeight: "25px" }}
                  onClick={onDiscardRefused}
                >
                  Discard
                </button>
                <button
                  type="button"
                  className="kd-btn"
                  style={{ minHeight: "25px" }}
                  onClick={onKeepRefused}
                >
                  Keep held
                </button>
              </div>
            </>
          )}

          {capsule.state === "permission_needed" && (
            <>
              <span className="kd-badge kd-badge-held">Permission needed</span>
              <span style={{ fontSize: "var(--text-xs)" }}>
                {capsule.reason ?? "Accessibility or microphone access requires one-click grant."}
              </span>
              <button
                type="button"
                className="kd-btn kd-btn-primary"
                style={{ marginLeft: "auto", minHeight: "25px" }}
                onClick={() => onNavigate("doctor")}
              >
                Open Doctor →
              </button>
            </>
          )}

          {capsule.state === "error" && (
            <>
              <span className="kd-badge kd-badge-danger">Notice</span>
              <span style={{ fontSize: "var(--text-xs)" }}>
                {capsule.reason ?? "Hold key a moment longer (250 ms minimum capture)."}
              </span>
              <button
                type="button"
                className="kd-btn"
                style={{ marginLeft: "auto", minHeight: "25px" }}
                onClick={() => onSimulateState("idle")}
              >
                Dismiss
              </button>
            </>
          )}

          {capsule.state === "model_loading" && (
            <>
              <span style={{ color: "var(--muted)", display: "inline-flex" }}>
                <BrandGlyphMonoV3 size={16} />
              </span>
              <span style={{ fontSize: "var(--text-xs)", fontWeight: 600 }}>
                Warming verified local ASR weights (≤250 MB resident budget)…
              </span>
              <span className="kd-shimmer" aria-hidden="true" style={{ marginLeft: "auto" }}>
                <span />
              </span>
            </>
          )}
        </div>

        <button
          type="button"
          className="kd-btn"
          aria-expanded={simOpen}
          onClick={() => setSimOpen((open) => !open)}
        >
          {simOpen ? "Hide States" : "Test 10 States"}
        </button>
      </div>

      {simOpen && (
        <div className="kd-sim-bar" role="group" aria-label="Simulate 10 capsule micro-states">
          {SIM_STATES.map((item) => (
            <button
              key={item.id}
              type="button"
              className="kd-btn"
              aria-pressed={capsule.state === item.id}
              style={
                capsule.state === item.id
                  ? {
                      background: "var(--accent)",
                      color: "var(--on-accent)",
                      borderColor: "var(--accent)",
                    }
                  : { minHeight: "24px", padding: "0 8px" }
              }
              onClick={() => onSimulateState(item.id)}
            >
              {item.label}
            </button>
          ))}
        </div>
      )}
    </header>
  );
}
