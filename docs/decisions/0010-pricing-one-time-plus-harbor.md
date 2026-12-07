# ADR-0010: Pricing & Open-Core Packaging — Sharpened Direction B+ (Free MIT Core + Paid Fleet/Conductor & Regulated Tiers)

- **Status:** Accepted
- **Date:** 2026-07-07 (Amended 2026-12-07 per Operator Decisions D2, D3, D4)
- **PRD items affected:** PRD §6, §12 (supersedes the pricing half of ADR-0008 and the July 2026 `$79` commodity-dictation Pro gate); pairs with ADR-0009 (Relay) and ADR-0027 (Conductor security)

## Context

ADR-0010 originally kept Core local dictation free under MIT (`$0`) while gating single-device cleanup/profiles/snippets/personalization behind a `$79` one-time Pro tier and bundling Relay + Conductor into a `$189` Captain tier alongside an optional `$6/mo` Harbor hosted-services plan.

By December 2026, market movement made gating single-device cleanup, profiles, or lexical correction behind `$79` untenable: free MIT tools (Handy, Hex v3.6.0 with 32 MB Span-CRF cleanup and correction learning) and low-cost cross-platform tools (Spokenly `$0` Free / `$39` lifetime Local+) ship single-device local dictation and cleanup for free or half that price, while Apple, Microsoft, Google, and OpenAI bundle baseline voice input. Meanwhile, **no product ships a zero-clipboard trust-grade native delivery engine paired with an end-to-end encrypted (`Noise_XX`) multi-machine Fleet/Tailnet/SSH voice control plane, a cryptographically bound 4-Tier physical Confirm Gate, and a BIPA-safe zero-biometric architecture.**

## Decision (Amended 2026-12-07 — Sharpened Direction B+)

1. **Make the entire single-device trust-grade dictation instrument `$0` MIT Open Core (`kaydence-core`).** Drop the `$79` paywall on single-machine cleanup, profiles, snippets, and **Personal Lexicon** (renamed from *Voiceprint*, D4) so nothing slows adoption or trust verification.
2. **Monetize the multi-machine agent/fleet control plane and air-gapped regulated deployments**, keeping the generating rule intact: *capabilities your own machines perform are available one-time (with optional annual update pass); regulated team governance is per-seat; Harbor hosted services remain deferred until post-PMF recurring server demand exists.*

| Tier | Price | License & Boundary | Contains | Job |
|---|---|---|---|---|
| **Core** | **$0** · MIT | Public MIT open-core (`LICENSE`) | Local 3-OS dictation (`Raw` + `<50 ms` `Span-CRF` `Light` cleanup), global hotkey, native zero-clipboard insertion, secure-field refusal, focus binding, ephemeral WAL + Held recovery, local SQLite history, per-app profiles, snippets, single-device **Personal Lexicon** (text-only, zero biometrics), redacted local diagnostics | Undisputed trust + distribution engine ("never leak, never lose, never lag") |
| **Pro / Fleet** | **$59 launch / $79 one-time** per major (or **$49/yr** continuous updates) | Commercial multi-host extension crate/module boundary | Multi-machine E2E `Noise_XX` **Fleet Relay** over Tailscale/LAN/SSH (ADR-0009), multi-host **Conductor** agent voice plane with 4-Tier physical Confirm Gate & hash-chained JSONL audit log (ADR-0027), deterministic voice-to-schema macros, opt-in `Full` local SLM rewrite | Monetizes the uncontested multi-machine developer & agent-fleet wedge |
| **Regulated / Team** | **$199 / seat / yr** | Commercial enterprise policy & compliance pack | Air-gapped zero-egress build, signed organizational policy manifests (enforced `UnknownFieldPolicy::Strict` + `0`-day ephemeral WAL), central tamper-evident audit export, BIPA / HIPAA / attorney-client privilege technical attestation | High-margin legal, healthcare, defense, and enterprise engineering teams |
| **Harbor** *(Deferred)* | Deferred post-PMF | Self-hostable reference required before launch | Future optional hosted off-LAN rendezvous relay or encrypted backup only where IDC incurs recurring server cost; **never gates local or tailnet features** | Keeps Phase 0–2 100% focused on shipping desktop + fleet value with zero cloud ops drag |

## Open-Core Architectural Boundary (D3)

- **MIT Core (`apps/desktop/src-tauri` core pipeline + `LICENSE`):** Hotkeys, audio capture, ephemeral WAL, VAD, `AsrEngine` adapters, rule + Span-CRF cleanup, dictionary/snippets, **Personal Lexicon** (text-only), native 3-OS injection + secure-field refusal, local SQLite history, local 4-Tier Confirm Gate evaluator, and redacted diagnostics remain MIT open source and auditable line-by-line.
- **Commercial Fleet / Regulated Boundary:** Multi-host `Noise_XX` Fleet Relay mesh orchestration, remote SSH/tailnet Conductor session routing, and signed enterprise admin policy enforcement live behind clean module/crate seams (`relay/`, multi-host `conductor` transport, enterprise policy verifier) with local offline license verification (zero accounts, zero telemetry, zero phone-home).

## Consequences

- Single-device users get a complete, uncompromising daily-driver dictation tool under MIT with zero artificial "edit-tax" paywalls.
- *Voiceprint* is retired permanently in favor of **Personal Lexicon** across code, docs, and UI (D4), backed by a strict UTF-8 lexical-only data plane (zero acoustic embeddings or biometric identifiers).
- Harbor billing/server work is explicitly off the critical path until Core `0.1` and Conductor Fleet alpha prove daily retention.
- Gemma 3 1B (Gemma Terms) remains download-on-demand behind `license_review_required: true` (`models/registry.json`); default shipped/recommended cleanup and ASR paths prefer MIT / Apache-2.0 artifacts.
