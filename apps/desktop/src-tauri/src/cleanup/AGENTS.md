# cleanup/ — The Differentiator (treat as core IP)

## Owns
The Raw/Light/Full dial. Stage 1–2 (`Light`, ADR-0026): non-generative `SpanCrf`
token-sequence tagger + linear-chain CRF Viterbi decoder (`cleanup/span_crf.rs`)
handling filler removal, immediate stutter dedupe, spoken formatting/punctuation
commands, and self-correction repair retraction in `< 50 ms` on CPU without any
external LLM daemon. Stage 3 (`Full`): opt-in profile-prompt rewrite (local
Ollama or BYOK OpenAI-compatible when explicitly enabled by the user). Prompt
versioning under `prompts/`.

## Does not own
Per-app profile *selection* (profiles/ hands us the active profile),
dictionary replacements (dictionary/ runs after us), ASR.

## Invariants — these encode the product thesis, do not weaken them
1. **Raw means untouched.** Dial=Raw bypasses this module entirely.
2. **Light edits, never authors (ADR-0026).** `Light` runs exclusively through
   non-generative token-level sequence tagging (`SpanTag`) and enforces
   `span_crf::enforce_subset_invariant(raw, cleaned)` on every pass: every
   lexical word in the output must be a strict ordered subsequence of the raw
   ASR input (structural 0% word-hallucination guarantee inside `< 50 ms` CPU
   budget). Any primary tagger failure or subset violation falls back immediately
   to `DeterministicSpanTagger`. This is the structural guard against pitfall P4
   ("the soul is gone") and eliminates the Ollama/1B-LLM latency/RAM trap.
3. **Self-correction collapse keeps the corrected span:** "Tuesday, no wait,
   Friday" → "Friday". Marker lexicon lives in `rules/corrections.rs`,
   locale-aware, with a golden test per marker.
4. **Fallback chain:** LLM unavailable/timeout (>800 ms Light budget) →
   rule-engine output → never block injection on a model.
5. **Prompts are versioned artifacts.** Any prompt change updates its golden
   transcript suite in the same PR; CI diffs outputs against goldens.
6. Both raw and cleaned text persist to history for every session (enables
   future correction-learning, P1-3, and user trust via diff view).

## Quality bar
The PRD metric lives here: ≥95% of golden-corpus dictations need zero manual
edits at Light. The corpus (`tests/corpus/`) must include: fillers, mid-
sentence restarts, technical vocab, numbers/dates/times, spoken punctuation,
multi-clause corrections, and deliberately messy thinking-out-loud samples.

## Pitfalls
LLMs in non-English locales substituting languages mid-output (observed in a
competitor) — assert output language matches input. Never let Full mode become
the silent default through a profile misconfiguration: profile-driven dial
escalation to Full requires the profile to have been user-edited, not shipped.
