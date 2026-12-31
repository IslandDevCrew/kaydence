import type { HeldUtteranceDto } from "../types/ipc";

// Rust only supplies a target name while a native window identity is retained.
// A missing, protected or uncertain destination must never advertise Retry.
export function showRetry(entry: HeldUtteranceDto): boolean {
  return Boolean(entry.targetApp?.trim()) && !entry.transientOnly &&
    (entry.reason === "focus_changed" || entry.reason === "no_focus");
}

export const retryDelayMs = 5000;

// Presentation timeout only. The native command still owns all delivery checks.
export function retryStep(wallMs: number, focused: boolean, monotonicMs: number): number | "cancel" | "insert" {
  // A wall-clock adjustment cannot shorten the grace period. A suspended
  // monotonic clock cannot revive a countdown that expired during sleep.
  if (![wallMs, monotonicMs].every(ms => Number.isFinite(ms) && ms <= retryDelayMs && ms >= -1500)) return "cancel";
  const remainingMs = Math.max(wallMs, monotonicMs);
  if (remainingMs > 0) return Math.ceil(remainingMs / 1000);
  return focused ? "cancel" : "insert";
}
