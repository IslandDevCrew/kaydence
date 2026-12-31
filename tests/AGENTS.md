# tests/ — Integration & Pipeline Tests

Unit tests live beside code; this directory holds what crosses module
boundaries.

## Required suites (merge gates marked ⛔)
- ⛔ `crash_recovery` — kill -9 mid-session at randomized stages; audio file
  playable, history row recoverable on next launch.
- ⛔ `short_utterance` — 0.3–1.5 s golden clips; zero empty/truncated finals
  (pitfall P1).
- ⛔ `event_sequences` — assert the SessionEvent order for: happy path,
  focus-change hold, secure-field hold, LLM timeout fallback, engine fallback.
- `build_and_run.sh` — macOS Run/Verify harness contract: failed launchers are
  rejected, live app processes survive terminal handoff, the release bundle is
  staged and ad-hoc signed with `io.kaydence.app`, and Tauri's embedded custom
  protocol is enabled.
- `linux-desktop-smoke.sh` — GitHub-hosted Ubuntu CI only. Under `xvfb-run -a
  dbus-run-session --`, extract the single built `.deb` into a private temporary
  tree. The hosted test needs `at-spi2-core` for the private accessibility bus.
  Check both packaged `record status` clients, file and socket permissions,
  and duplicate profile refusal before practice or history cleanup. Its
  `linux-accessibility.c` helper visits five views through the launched app's
  AT-SPI navigation buttons and checks a unique control or region in each.
  It never invokes commands, edits text or records the screen. This uses
  synthetic markers and no recordings. It provides no live desktop, compositor,
  microphone, injection or ASR evidence.
- `inject_matrix.md` — manual delivery checks with disposable data and a
  script-free local receiving page in `delivery.html`. The fixture is never
  packaged into Kaydence. It does not collect results or grant permissions.
- `corpus/` — golden audio + expected outputs powering the ≥95% zero-edit
  metric; grow it with every real-world miss (a user-reported transcription
  bug is not fixed until its clip is in the corpus).

## Rules
Tests run headless on CI for all three OSes wherever feasible; injection tests that
need a real session run in the nightly job against a VM matrix. Flaky tests
are quarantined within 24 h and fixed within a week — a flaky gate is no gate.
