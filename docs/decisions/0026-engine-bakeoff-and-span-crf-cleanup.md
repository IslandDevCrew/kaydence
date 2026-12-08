# ADR-0026: Idle-TTL ASR state eviction, Phase 1.5 engine bake-off, and zero-hallucination Span-CRF cleanup

- **Status:** Accepted — ratified by operator D8 approval on 2026-12-07.
- **Date:** 2026-12-07
- **PRD items affected:** P1-P0-2 (local ASR dual path), P1-G3 (latency &
  `<= 250 MB` idle RAM budget), P2-1 (Light/Full cleanup dial, zero-edit rate
  `>= 95%`), Pitfall P3 (idle resource hogging), Pitfall P4 ("the soul is gone"
  hallucinations/rewrites).

## Context

Two concrete architectural findings emerged from cross-platform PR #58
measurements and the December 2026 market/model audit:

1. **Resident `WhisperState` footprint on quality models.** Retaining one
   `WhisperState` across dictations (ADR-0024) eliminated `14–167 ms` per-pass
   allocation overhead and converged `base.en-q5_1` resident RAM at
   `151–162 MB` across macOS, Linux, and Windows (`<= 250 MB` budget). However,
   raw Metal T4 logs show that `large-v3-turbo q5_0` (`573.4 MB` weights)
   allocates **`428.32 MB` of KV + compute buffers inside `WhisperState` alone**
   (`kv_self 10.49 + kv_cross 31.46 + kv_pad 7.86 + conv 37.69 + encode 216.15 + cross 24.63 + decode 100.04 MB`,
   plus `~93 MB` reserved logits). Keeping `WhisperState` (and oversized model
   contexts) permanently resident during long idle periods violates the
   `<= 250 MB` idle RAM constitution (`AGENTS.md` §2 #7, §5).
2. **Generative SLMs blow CPU cleanup latency and hallucinate.** On reference
   laptop CPUs without discrete GPUs, `0.8B–4B` generative SLMs incur
   `2.3–8.4 s` time-to-first-token (blowing the `<= 800 ms` Light cleanup
   budget 3–10×) and carry structural prompt-injection / content-invention risk
   (Pitfall P4). Conversely, a **token-span sequence tagger (`Span-CRF`,
   ~30 MB INT8 encoder + linear-chain CRF Viterbi head)** runs in `< 50 ms` on
   CPU (`< 0.2 ms` for the deterministic tagger floor) and is **incapable of
   hallucinating words** because every output word is selected directly from the
   input token stream.

## Decision

### 1. Configurable Idle-TTL ASR State & Oversized-Model Eviction (`engine/`)

- Extend `AsrEngine` and `EngineStack` with `evict_if_idle(now: Instant) -> bool`
  and `evict_idle_state() -> bool` backed by a pure, clock-testable
  `IdleResidencyPolicy` (`DEFAULT_IDLE_STATE_TTL = 90 s`; tighter `30 s` default
  for oversized quality models `> 180 MB`).
- In `WhisperCppEngine`:
  - Back-to-back dictations within the TTL window reuse the warm
    `WhisperState` at zero allocation cost (preserving ADR-0024's speed).
  - Once idle past `idle_ttl`, `evict_if_idle` drops `self.state = None`
    (`whisper_free_state`), reclaiming `~89 MB` on `base.en` (returning Windows
    idle RAM to `~73 MB`) and `428.3 MB` on `large-v3-turbo`.
  - When `spec.artifact_size_bytes > DEFAULT_RESIDENT_MODEL_CAP_BYTES`
    (`180 MiB`, e.g. `large-v3-turbo` or future `0.6B` Parakeet/Nemotron tiers),
    `evict_if_idle` also drops `self.ctx = None` so **at-rest idle RAM returns
    below `250 MB` (`< 80 MB`)**, lazy-reloading seamlessly on the next capture
    or explicit pre-warm.

### 2. Zero-Hallucination `SpanCrf` Token-Span Cleanup Architecture (`cleanup/span_crf.rs`)

- Replace ad-hoc string rewriting as the Light-mode architecture with a formal
  **`SpanCrf` token-span tagger pipeline** (`cleanup/span_crf.rs`) built around
  11 structural edit tags:
  - `Keep` — retain the input lexical token.
  - `DropFiller` — drop filler/disfluency/stutter/command tokens (`"um"`,
    `"uh"`, `"you know"`, `"i mean"`, `"sort of"`, `"kind of"`, consecutive
    stutters).
  - `DropRepair` — drop retracted/repaired spans before self-correction markers
    (`"no wait"`, `"scratch that"`, `"actually"`, `"sorry i meant"`,
    `"or rather"`).
  - `PunctComma`, `PunctPeriod`, `PunctQuestion`, `PunctExclamation`,
    `PunctColon`, `PunctSemicolon`, `PunctNewLine`, `PunctNewParagraph` — retain
    the lexical token and emit structural punctuation/formatting.
- Include:
  1. **`SpanTagger` trait** (`< 50 ms` CPU budget contract,
     `SPAN_CRF_CPU_BUDGET_MS = 50`) so an Apache-2.0 ~30 MB INT8 ONNX / `tract`
     encoder plugs straight into `SpanCrfPipeline::with_tagger(...)` in Phase
     1.5 with zero pipeline changes.
  2. **Pure-Rust Linear-Chain CRF Viterbi Decoder (`viterbi_decode`)** over the
     11 `SpanTag` states (`emissions [T][11]` + `transitions [11][11]`), ready
     for neural emission logits.
  3. **`DeterministicSpanTagger`** as the zero-dependency, sub-millisecond
     default and fallback floor.
  4. **Hard Lexical Subset-Invariant Gate (`enforce_subset_invariant`):**
     verifies that every emitted lexical token is an ordered subsequence of the
     raw input tokens. Any tagger output that invents a novel word, duplicates a
     token beyond its input count, or mismatches token length is rejected and
     falls back deterministically (`0.0%` hallucination guarantee).
- Generative `2B` models (Apache-2.0 `Qwen3.5-2B` / `MiniCPM-2B` class; avoid
  revenue-capped licenses) are reserved strictly for opt-in `CleanupDial::Full`
  behind the existing user-edited profile gate.

### 3. Phase 1.5 Fleet Engine Bake-Off Protocol (Decoupled from `0.1`)

- Shipping `0.1` uses the proven `whisper.cpp base.en-q5_1` + ADR-0024 lane.
- Post-`0.1`, run an evidence-gated fleet bake-off across the three reference
  machines (M5 Pro Mac, i7-1185G7 Windows x64 NUC testing AVX-512 + OpenVINO /
  DirectML EPs, i7-8650U Omarchy Linux AVX2 laptop) comparing:
  - `whisper-base.en-q5_1` (baseline)
  - `Parakeet-CTC-110M` / `Granite-Speech-470M-CTC` (strict `<= 250 MB` resident
    candidates)
  - `Parakeet-TDT-0.6B-v2/Ultra` & `Nemotron-Streaming-0.6B` paired with the new
    idle-TTL eviction policy above.
- Promotion requires beating baseline WER on the fleet's real-mic corpus while
  meeting `p95 <= 1,200 ms` CPU (`<= 700 ms` GPU) and `<= 250 MB` idle RAM.

## Consequences

- `large-v3-turbo` and future `0.6B` models gain a mechanical path to stay under
  `250 MB` at rest without sacrificing burst dictation speed.
- Light cleanup is structurally immune to word invention and runs well inside
  `< 50 ms` on CPU today, with Viterbi CRF decoding + `SpanTagger` seam ready
  for ~30 MB INT8 neural weights.
