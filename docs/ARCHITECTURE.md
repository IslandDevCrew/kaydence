# Kaydence Architecture

**Status:** v1.0 draft · Read root `AGENTS.md` first. ADRs in `docs/decisions/` record why.

## 1. Stack

- **Shell:** Tauri 2.x — Rust core + system webview. Chosen over Electron for
  footprint and over pure-native for single-codebase Mac/Win parity (ADR-0001).
- **Backend (the product):** Rust, in `apps/desktop/src-tauri/`. All capture,
  ASR, cleanup, injection, persistence.
- **Frontend (presentation only):** React + TypeScript in `apps/desktop/src/`.
  Settings, HUD overlay, history browser. No business logic.
- **ASR:** whisper.cpp bindings (GPU/Metal path) + ONNX Runtime for Parakeet V3
  (CPU path) + Silero VAD. Abstracted behind the `AsrEngine` trait (ADR-0002).
- **Cleanup:** staged pipeline — deterministic rule engine, then optional LLM
  (local Ollama or BYOK OpenAI-compatible endpoint) (ADR-0003).
- **Persistence:** SQLite (rusqlite) at the OS app-data dir; audio WAV/FLAC
  files alongside, WAL-style write-before-process.
- **Reference codebase:** Handy (MIT, github.com/cjpais/Handy) — we study its
  Tauri+Whisper+Parakeet+VAD plumbing and may vendor patterns with attribution
  (ADR-0004). We are not a fork; we are a superset with a cleanup layer.

## 2. Process & thread model

```
┌────────────────────────── Tauri process ──────────────────────────┐
│  Main thread: Tauri runtime, window/tray, IPC                     │
│  RT audio thread (cpal callback): ring buffer only — NEVER blocks │
│  Capture task: drains ring buffer → WAL file → VAD → ASR feed     │
│  ASR worker (dedicated thread/pool): model inference, partials    │
│  Cleanup task (tokio): rules → optional LLM call                  │
│  Injection (main/UI thread as required per-OS)                    │
└───────────────────────────────────────────────────────────────────┘
```

Rules:
- The cpal callback copies samples into a lock-free ring buffer and returns.
  Any allocation, lock, log, or syscall in that callback is a defect.
- Model load happens at startup or model-switch, never on the hot path. Keep
  the selected model resident (within the 250 MB idle budget — quantized).
- One dictation = one `SessionId` (ULID) threading through every stage and log line.
- The desktop tray owns the always-on runtime. Closing the cockpit destroys its
  WebView and releases the WebContent process without unregistering the global
  hotkey or stopping audio/pipeline state. Tray interaction recreates the main
  window from its checked-in Tauri configuration on every desktop; macOS reopen
  does the same. Explicit Quit exits.

## 3. Pipeline stages & ownership

| Stage | Module | Contract |
|---|---|---|
| Capture | `audio/` | Mic → ring buffer → WAL file; emits `AudioChunk` |
| Gate | `audio/` (VAD submodule) | Energy-based speech detection. Silero remains proposed under ADR-0016. |
| Preview | `live_preview.rs` | Optional CPU decoder → revisable draft for the main window only (ADR-0028) |
| Recognize | `engine/` | Joined speech after release → final recognition under ADR-0024 |
| Clean | `cleanup/` | `RawFinal` + dial + profile → `CleanFinal(text)` |
| Personalize | `dictionary/` | Term boosting (pre-ASR hints) + post-pass replacement + snippets |
| Target | `profiles/` | Frontmost-app detection → `AppProfile` (tone, dial override, prompt) |
| Deliver | `inject/` | `CleanFinal` → focused field; fallback clipboard w/ restore |
| Remember | `history/` | Persist session row: audio path, raw, clean, app, timings |
| Configure | `settings/` | Single source of config truth; typed; hot-reload |

### Listening views and final delivery

[ADR-0028](decisions/0028-local-dictation-preview.md) allows live drafts for the
current window. A separate worker reads up to ten seconds of already-written
audio from the local recovery file. It checks app identity and field eligibility
before and after decoding. Closing the window or changing the model revokes the
preview. Stopping capture invalidates late results.

A draft is display-only. The final path alone supplies text for delivery and
history. Split compares successive recognition results. The separate predictive
suggestions in ADR-0005 remain future work. A failed segment blocks automatic
delivery of an incomplete transcript. History expiry uses the database creation
time, independent of the elapsed session clock.

### Private practice and microphone health

**Try mic** records a separate local sample with a 30-second limit. Only the
focused main window starts practice. The recording uses a temporary WAV under
`practice/sessions`. Practice has no delivery target, history writer, clipboard
action or draft worker. Finish shows Raw and Light side by side. Cancel, loss
of window focus, close, timeout and quit clear practice. Startup removes
orphaned practice files separately from normal crash recovery.

Microphone readiness starts with a received input buffer. A sustained input
stall, stream error or sample loss blocks automatic delivery. Pause discards
incoming audio while leaving the device open. The first packet after resuming
is also discarded to avoid writing buffered audio from the pause. Switching
focus to control dictation may cause a Held result, as with any focus change.

Before recognition, a local acoustic screen looks for nearby voiced frames
with changing amplitude and waveform. Uncertain non-silent audio stays
recoverable in ordinary history, subject to secure-field refusal and retention.
This heuristic can miss whispers or admit changing background sounds. It
does not identify the speaker. No extra model, network or permission is used.

### Personal corrections and destination preferences

A user can teach a correction from the last sent text, then undo the last
edit. The editor checks that the saved rule still matches before undoing.
Model changes rebuild the recognizer with the current enabled dictionary.
App cleanup preferences store an existing app name and exact identifier.
Raw and Light apply from the next capture. Default removes an override.
A successful Held retry follows the same playback retention policy as a
normal delivery. Cleanup errors never make an already sent phrase retryable.

## 4. Event contract (the only coupling allowed between stages)

Rust enum (single source of truth; frontend mirrors via generated TS types):

```rust
enum SessionEvent {
    Started { id: SessionId, target_app: AppRef, at: Instant },
    AudioPersisted { id: SessionId, wal_path: PathBuf },
    Partial { id: SessionId, text: String, t_lag_ms: u32 },
    RawFinal { id: SessionId, text: String },
    CleanFinal { id: SessionId, text: String, dial: CleanupDial },
    Injected { id: SessionId, method: InjectMethod },
    Held { id: SessionId, reason: HoldReason },      // e.g., focus changed, secure field
    Failed { id: SessionId, stage: Stage, error: String }, // text preserved in history regardless
}
```

Every stage consumes upstream events and emits its own; no stage imports
another stage's internals. Integration tests in `tests/integration/` assert
event sequences for: normal flow, crash-mid-session, focus-change, secure
field, short utterance (<1 s), cleanup-LLM timeout.

## 5. Platform abstraction

`inject/`, `hotkeys/`, and parts of `audio/` and `profiles/` are the only
modules allowed `#[cfg(target_os)]` blocks, each behind a trait:

- macOS: Accessibility API insertion; CGEvent fallback; AX frontmost-app;
  global monitor for hotkeys (needs Input Monitoring + Accessibility perms —
  first-run flow must request them gracefully).
- Windows: UI Automation `ValuePattern`/`TextPattern` insertion; `SendInput`
  fallback; `GetForegroundWindow` + process name for profiles; RegisterHotKey
  / Raw Input for hotkeys.
- Linux (ADR-0011, first-class): **two display-server backends** behind the same
  `inject/` trait. **X11** — XTest key synthesis; `_NET_ACTIVE_WINDOW` + WM_CLASS
  for frontmost-app profiles; XGrabKey for hotkeys. **Wayland** — virtual-keyboard
  / input-method protocols (`zwp_virtual_keyboard_v1`, input-method-v2) and the
  desktop portals (`org.freedesktop.portal.*`, `GlobalShortcuts`) where a
  compositor exposes them; app detection via the portal / compositor where
  permitted, else a documented degraded mode. Wayland is the highest platform
  risk — spiked early in P1. **As built (ADR-0023, Omarchy/Hyprland first):**
  keystrokes via `zwp_virtual_keyboard_v1` with per-injection Unicode keymaps
  (rootless); frontmost app + focus binding via Hyprland IPC; the Wayland hotkey
  is a compositor keybinding running `kaydence-ctl record …`, which reaches the
  app over a private per-user control socket and becomes the same Press/Release
  edges as a native grab. GNOME/KDE keep the uinput opt-in until the portal +
  libei rung lands.

The clipboard fallback is shared across all three OSes: snapshot → set → paste
keystroke → restore, bounded at 200 ms, with the snapshot kept until restore
confirms.

## 6. Cleanup stage design (the differentiator — treat as core IP)

1. **Rule engine (always available, ~0 ms):** filler-token removal ("um",
   "uh", "you know" — locale-aware list), repeated-word dedupe, basic
   punctuation/capitalization, spoken-command tokens ("new line", "bullet").
2. **Self-correction collapse:** detect retraction markers ("actually",
   "no wait", "scratch that", restart-of-clause) → keep the corrected span.
   Rules catch the easy 80%; the LLM pass catches the rest in Light mode when
   a local model is available.
3. **LLM pass:** strict prompt contract — *edit, don't author*. Output must be
   a transformation of the input; we diff-check that token overlap stays above
   a threshold in Light mode and reject hallucinated rewrites (fall back to
   rule-engine output). Prompts live in `cleanup/prompts/` and are versioned;
   changing one requires updating its golden-transcript test set.
4. **Dial semantics:** Raw = stage skipped. Light = rules + constrained LLM.
   Full = profile prompt rewrite. Per-app override; per-invocation override
   via secondary hotkey.

## 7. Model management

`models/` defines a registry (JSON): name, task, file, sha256, size, source
URL, license, min-hardware. The app downloads on demand, verifies checksums,
stores under app-data. **No weights in git.** ≥2 interchangeable local ASR
models at all times (supply-chain/licensing hedge).

## 8. Observability & Redacted Diagnostics (local-only, D11)

Structured tracing (`tracing` crate) to a local rotating file, per-session
timing spans matching the budget table. A "Permission & Hotkey Doctor" panel in
the UI reads runtime permission/hotkey health and offers a one-click **Redacted
Diagnostics Bundle** (`diagnostics/`): OS, CPU architecture, app/schema version,
active engine/cleanup mode, hotkey backend, ephemeral WAL & memory policy flags,
audio device count, and sanitized error codes — **strictly zero audio samples,
zero transcripts, zero Personal Lexicon entries, and zero home-directory/PII
paths**. Nothing is ever transmitted automatically. `--bench` mode emits the
timing table `scripts/bench.sh` consumes.

## 6b. Whisper-Ahead: prediction + context (ADR-0005 / 0006 / 0007)

**Prediction is a parallel, local-only layer**, orthogonal to the cleanup dial.
It branches off the same speech stream and obeys: only committed text injects;
dictation always wins latency contention.

### Surface router
At session start, `prediction/` asks `profiles/` whether the frontmost app can
host the HUD overlay (capability table + per-app override):
- **Surface A (HUD dual-line):** Streaming (continuous, ≤400 ms) or Paused-Merge
  (5 s). Tokens + an anchor hint go to the frontend; the blue lane tracks the
  mic's column. Merge → `PredictionMerged` → frontend gold pulse (~0.5 s) →
  settles to text color.
- **Surface B (inline fallback):** streaming disabled; after 10 s pause, one
  inline ghost the host app renders; Tab accepts.

### Context (opt-in, in-memory)
`context/` supplies surrounding text to the prediction context builder — Tier 1
accessibility read (AX/UIA) or Tier 2 local OCR — held in memory, never persisted
or transmitted (non-negotiable #1, ADR-0006). Bounded in size and frequency to
protect the prediction budget.

### Merge matcher
Compares newly recognized tokens against the live prediction (normalized,
leading-token / prefix match); say → merge; Tab/Shift-Tab → explicit accept;
mismatch → dismiss + re-guess. Word-by-word, accept-all via Shift-Tab.

### Timing ladder (configurable)
`5 s` → Surface A paused-merge prediction · `10 s` → Surface B inline prediction ·
`20 s` of silence → recording auto-stops (10 s + 5 s decide + 5 s grace).

### Events added to SessionEvent (§4)
`PredictionOffered{tokens, mode, surface}` · `PredictionMerged{tokens, source}` ·
`PredictionDismissed{reason}` · `PredictionStale`. Same coupling rule: stages
emit/consume events only.

### Analytics
`prediction_events` (extends `history/`): tokens, mode, surface, source, app, ts.
Aggregations power a local dashboard (words merged, offered-vs-merged acceptance,
by app, model). Local-only, exportable, deletable.

## 9. Flagship trio (P4 — ADR-0009, ADR-0027, PRD P4-1..P4-9)

Three modules structurally dependent on the local-first core so a cloud
incumbent cannot copy them without abandoning its architecture. All obey the
event-contract coupling rule (§4) and the privacy line (non-negotiable #1).

- **`Personal Lexicon` (formerly `voiceprint/`) — text-only on-device personalization (P4-1..P4-5, D4).**
  Operates strictly downstream of ASR text output on UTF-8 `(spoken, replacement, category)`
  lexical entries (`lexicon.json`, `0600` private permissions, feeding `dictionary/`
  replacements and recognition text prompt hints). **Hard zero-biometric boundary:**
  never accesses raw audio waveforms, mel spectrograms, or speaker embeddings
  (BIPA / CUBI / GDPR Art. 9 safe; backward-compatible deserialization preserves
  `#[serde(alias = "voiceprint")]`). Gate (P4-5): a *measured* acceptance-rate
  lift vs. baseline or it does not advertise.
- **`relay/` — cross-device continuity (P4-6, P4-7; ADR-0009).** mDNS discovery +
  SAS short-code pairing; `Noise_XX` E2E transport; CRDT sync of dictionary /
  profiles / Personal Lexicon / analytics; optional self-hostable rendezvous for
  off-network. Gate (P4-2): ≤500 ms added latency on LAN, E2E, zero cloud.
  Crypto design is a critical decision path — operator review before build.
- **`conductor/` — 4-Tier voice control plane (P4-8, P4-9; ADR-0027).** Local MCP
  server (`stdio` / `0700`+`0600` UDS / owner-DACL Named Pipe; 5-check anti-DNS-rebinding
  if HTTP) + multi-host Fleet mode via Relay. Enforces **Hardware PTT**,
  **Zero-Voice-Confirm (`voiceConfirmAllowed: false`)**, Unicode BiDi/ANSI sanitization,
  Hard-Forbidden Rust policy blocks, 4-Tier risk gating (`tier0_read`, `tier1_reversible`,
  `tier2_mutate` w/ 500 ms arming, `tier3_destructive` w/ 500 ms arming + 800 ms hold),
  JCS SHA-256 `canonicalHash` TOCTOU binding, and a tamper-evident SHA-256 hash-chained
  local JSONL audit log (`conductor-audit.jsonl`). Gate (P4-8): confirm-gate suite 100%.

## 10. Open-Core License & Module Boundary (D3, ADR-0010)

Kaydence separates its MIT open-core desktop dictation engine from commercial
multi-machine fleet and enterprise governance modules along strict Rust module/crate seams:

| Layer | License | Modules / Scope |
|---|---|---|
| **`kaydence-core` (Single-Device Desktop)** | **MIT** (`LICENSE`) | `hotkeys/`, `audio/` (ephemeral WAL + Silero VAD), `engine/` (`AsrEngine` adapters), `cleanup/` (rules + `<50 ms` Span-CRF), `dictionary/` + single-device `Personal Lexicon`, `profiles/`, `inject/` (native 3-OS insertion + secure-field refusal + focus guard), `history/` (`0600` SQLite), `diagnostics/` (redacted zero-PII bundle), local `conductor/` 4-Tier Confirm Gate evaluator, and React/Tauri desktop shell |
| **Pro / Fleet Extension** | Commercial (offline key, zero telemetry) | `relay/` (`Noise_XX` multi-machine mesh sync & remote audio/text continuity), multi-host `conductor` Tailscale/SSH agent routing, and voice-to-schema fleet macros |
| **Regulated / Team Pack** | Commercial per-seat (air-gapped) | Signed organizational policy verifier (locked `UnknownFieldPolicy::Strict` + `0`-day ephemeral WAL), central hash-chained audit verification/export tooling, and compliance attestation bundle |

Invariants across both open-core and commercial layers: **zero accounts required for core dictation, zero background telemetry, zero cloud screen capture, and zero network egress unless explicitly enabled and allowlisted in `scripts/network-allowlist.json`.**
