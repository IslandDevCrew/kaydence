# ADR-0027: Conductor Voice-for-Agents & Local MCP Security Architecture

- **Status:** Accepted
- **Date:** 2026-12-07 (Approved under Operator Decisions D2, D4, D9)
- **PRD items affected:** P2-2, P4-1..P4-4 (Personal Lexicon boundary), P4-8, P4-9 (Conductor & Confirm Gate); reinforces Non-Negotiables #1 (Privacy) and #8 (Secure Refusal)

## Context

Under Direction B+ (ADR-0010), Kaydence extends its local-first dictation core into **Conductor**: a provider-neutral voice control plane for coding agents and multi-machine developer fleets (local MCP + Tailscale/LAN `Noise_XX` Relay).

Routing spoken language to autonomous tools changes the threat model fundamentally:
1. **Ambient & Indirect Voice Prompt Injection:** A YouTube video, Zoom call, screen reader, speaker loopback, or room bystander speaking a trigger or *"confirm"* phrase could trigger remote code execution if voice alone can initiate or approve actions.
2. **Localhost MCP Exposure:** Naive `http://127.0.0.1:<port>` MCP servers are vulnerable to browser DNS rebinding, simple-request CSRF (`text/plain` POST without CORS preflight), and unauthenticated same-UID process abuse.
3. **Binary Confirm-Modal Failure Modes:** A single binary *"Confirm / Cancel"* modal fails under alert fatigue, focus-stealing keystroke races (`Enter`/`Space` mid-typing), dictation-hotkey overloading, Unicode BiDi/ANSI command redressing, and preview-vs-execute TOCTOU divergence.
4. **Biometric Regulation Trap:** Using speaker-embedding verification ("voiceprints") to filter ambient speakers—or feeding raw audio into personalization—triggers statutory biometric obligations under Illinois BIPA (`740 ILCS 14/10`), Texas CUBI, Washington RCW 19.375, and EU GDPR Article 9.

## Decision

Adopt a **hardware-gated, zero-voice-confirm, cryptographically bound 4-Tier Conductor architecture** paired with a **zero-biometric lexical boundary**:

### 1. Hardware Push-to-Talk & Zero-Voice-Confirm Invariants
- **Strict Data vs. Control Plane Separation:** Standard dictation (`RightAlt` / `F13`) is pure text data and **never** parses agent commands. Conductor requires a distinct physical hardware chord/action; always-on wake-word execution is permanently banned.
- **Zero-Voice-Confirm (`voiceConfirmAllowed = false`):** Spoken words (*"yes"*, *"confirm"*, *"ship it"*) can **never** approve a mutating or destructive proposal. Voice input while a Confirm Gate is active may only **cancel/abort** or **revise** the proposal (which recomputes its hash and resets the arming timer).
- **No Biometric Speaker ID:** Ambient injection is defeated via physical PTT + physical confirmation, never via voiceprint speaker embeddings.

### 2. Local MCP & Multi-Machine Relay Transport Security
- **Primary Local MCP Transport:** `stdio` (zero listening sockets; unreachable from browsers) or per-user `0700`/`0600` Unix Domain Socket (`$XDG_RUNTIME_DIR/kaydence/mcp.sock` with `SO_PEERCRED` / macOS `LOCAL_PEERCRED` + code-signature check) and Windows Named Pipe (`\\.\pipe\kaydence-mcp-<sid>` with owner-only DACL + `PIPE_REJECT_REMOTE_CLIENTS`).
- **Loopback HTTP Defense-in-Depth (if an HTTP MCP client is explicitly enabled):** Bind strictly to `127.0.0.1` ephemeral port and enforce all five checks on every request: (1) exact `Host: 127.0.0.1:<port>` check (blocks DNS rebinding), (2) reject any request carrying `Origin`, `Referer`, or `Sec-Fetch-Site` headers (blocks all browser CSRF/extensions), (3) require `Content-Type: application/json`, (4) constant-time 256-bit per-boot CSPRNG Bearer token verification, and (5) per-session capability ceiling.
- **Multi-Machine Relay:** Layer ADR-0009 `Noise_XX` (SAS-paired Ed25519 static keys in OS Keychain/DPAPI/keyring + ChaCha20-Poly1305) inside one-way Hub-and-Spoke Tailscale Grants (`tag:coordinator -> tag:fleet-*`), verifying peer identity via Tailscale LocalAPI WhoIs + anti-replay nonces.

### 3. Four-Tier Blast-Radius Confirm Gate & Hard-Forbidden Policy
Every proposed agent command is sanitized (stripping/flagging Unicode BiDi overrides `U+202A..U+202E`, `U+2066..U+2069`, ANSI escapes, and control bytes), canonically hashed (`SHA-256` over versioned canonical payload), and classified in Rust:

| Tier | Wire Tag | Examples | Enforcement & Physical Gesture |
|---|---|---|---|
| **Tier 0: Read-Only** | `tier0_read` | `git status`, `git diff`, `cargo check`, `ls`, read-only inspection | Auto-allowed within workspace jail; non-modal status pill (eliminates alert fatigue); logged |
| **Tier 1: Reversible Local** | `tier1_reversible` | Scoped workspace file edit, `git checkout -b`, `cargo fmt`, unit tests | Compact preview + `500 ms` anti-clickjacking arming delay + deliberate keyboard/click confirm (never dictation PTT key) |
| **Tier 2: Mutate / External** | `tier2_mutate` | `git push`, `gh pr`, package install, network fetch, remote fleet command | Full verbatim command inspection + `500 ms` arming delay + explicit physical chord/button confirm bound to `canonicalHash` |
| **Tier 3: Destructive** | `tier3_destructive` | `rm -rf` inside project, `git reset --hard`, `git push --force`, `DROP`/`DELETE`, `kill` | Full verbatim warning + `500 ms` arming delay + **`800 ms` continuous physical hold-to-confirm** (or OS biometric) bound to `canonicalHash` |
| **Hard-Forbidden** | `forbidden` | Root/disk wipes (`rm -rf /`, `mkfs`, `dd of=/dev/`), credential/SSH/keychain/`.env` exfiltration, `curl \| sh`, tampering with Kaydence Confirm Gate / security settings | **Refused unconditionally in Rust (`allowed: false`) before UI confirmation is possible** |

### 4. Tamper-Evident Hash-Chained Local Audit Log
- Every Conductor decision (`approved`, `denied`, `blocked_forbidden`) appends an entry to `$APPDATA/conductor-audit.jsonl` (`0600` permissions on Unix, excluded from Spotlight/Time Machine).
- Each entry records `seq`, `timestampMs`, `proposalId`, `tier`, `approved`, `decision`, `targetHost`, `summary`, `canonicalHash`, `voiceConfirmUsed: false`, `prevEntryHash`, and `entryHash = SHA-256(prevEntryHash | seq | timestampMs | proposalId | tier | decision | canonicalHash)`. Any deletion, insertion, or modification breaks hash-chain verification.

### 5. Personal Lexicon Zero-Biometric Boundary (D4)
- Correction learning (**Personal Lexicon**) operates strictly downstream of ASR text output (`(spoken, replacement, category)` UTF-8 strings). Zero audio waveforms, mel spectrograms, or speaker embeddings ever enter personalization, enforced mechanically in `scripts/check-privacy-posture.sh`.

## Consequences

- `apps/desktop/src-tauri/src/conductor/mod.rs` implements deterministic command sanitization, Hard-Forbidden policy blocks, 4-tier classification, SHA-256 canonical hashing, and the hash-chained `conductor-audit.jsonl` ledger with full unit test coverage.
- `scripts/check-privacy-posture.sh` gains mechanical bans against biometric/speaker-embedding primitives alongside screen-capture primitives.
- Any network-facing MCP HTTP listener or multi-host `Noise_XX` socket remains off by default (zero new network calls in default builds; `scripts/audit-network.sh` stays 100% green).
