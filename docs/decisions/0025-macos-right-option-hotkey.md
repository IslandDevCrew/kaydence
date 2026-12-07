# ADR-0025: macOS Right-Option hotkey via dedicated-thread CGEventTap with TCC fallback

- **Status:** Accepted — ratified by operator D10 approval on 2026-12-07.
- **Date:** 2026-12-07
- **PRD items affected:** P1-P0-1 (global hotkey, push-to-talk + toggle); P1-P0-8
  (first run must not start with a silently dead or broken default hotkey);
  `hotkeys/AGENTS.md` invariants 1–5 and 9.

## Context

Kaydence's documented cross-platform default hotkey is **hold Right-Alt /
Right-Option** (`settings::DEFAULT_HOTKEY_BINDING = "RightAlt"`). On macOS,
`tauri-plugin-global-shortcut` delegates to `global-hotkey` 0.8.0, which wraps
Carbon `RegisterEventHotKey`. Carbon cannot register bare modifier keys
(modifiers emit `flagsChanged`, never `kEventHotKeyPressed`), so
`global-hotkey`'s `key_to_scancode(Code::AltRight)` returns `None` and every
macOS launch fails with:

```text
Kaydence global hotkey disabled: Unable to register hotkey: Unknown scancode for AltRight
```

Additionally, macOS users regularly hold Option to type symbols and diacritics
(`⌥e`, `⌥c`, `⌥3`, `⌥-`), so a bare Right-Option listener must cancel dictation
cleanly whenever another key goes down during the hold (matching ADR-0022's
`Signal::Chord` contract on Windows).

### Empirical probe on Apple M5 Pro (`macOS 27.2.1`, Build `26B131`, 2026-12-07)

Before locking the design, a non-destructive native C probe tested CoreGraphics,
Accessibility, and IOKit preflights alongside `CGEventTapCreate` across tap
locations and option flags in an ungranted process (`AXIsProcessTrusted() == 0`,
`CGPreflightListenEventAccess() == 0`, `IOHIDCheckAccess(ListenEvent) == 2`):

| Probe configuration | Return value when TCC ungranted | Consequence |
|---|---|---|
| `kCGSessionEventTap` + `kCGEventTapOptionDefault` + `FlagsChanged` | **`NULL` (denied)** | Honest fail-closed; succeeds once Accessibility (`AXIsProcessTrusted`) is granted |
| `kCGSessionEventTap` + `kCGEventTapOptionDefault` + `FlagsChanged \| KeyDown` | **`NULL` (denied)** | Honest fail-closed; reuses the exact Accessibility grant `inject/macos.rs` already requires |
| `kCGSessionEventTap` + `kCGEventTapOptionListenOnly` + `FlagsChanged \| KeyDown` | **Non-null `CFMachPortRef`** | **Silent-death trap:** tap creation appears to succeed even with `CGPreflightListenEventAccess() == 0`, while macOS silently withholds untrusted keyboard events |
| `kCGHIDEventTap` + `kCGEventTapOptionDefault` + `FlagsChanged \| KeyDown` | **`NULL` (denied)** | Honest fail-closed |
| `kCGHIDEventTap` + `kCGEventTapOptionListenOnly` + `FlagsChanged` | **Non-null `CFMachPortRef`** | Same `ListenOnly` silent-death trap if not gated by explicit preflight |

Two load-bearing findings came out of this probe:

1. **Never rely on `CGEventTapCreate(..., ListenOnly, ...) != NULL` alone.** On
   macOS 27.2.1, `ListenOnly` taps return a non-null `CFMachPortRef` even when
   TCC permission is absent, violating `hotkeys/AGENTS.md` invariant 3 ("never
   silently dead").
2. **Active session tap (`kCGSessionEventTap` + `kCGEventTapOptionDefault`)
   fails closed when untrusted and shares the Accessibility grant** Kaydence
   already requires for `AXSelectedText` native injection (`inject/macos.rs`),
   avoiding a mandatory second TCC toggle when Accessibility is granted.

## Decision

Implement `hotkeys/macos.rs` + platform-agnostic pure tracking and fallback
helpers in `hotkeys/mod.rs`:

1. **Dedicated `CFRunLoop` input thread + decoupled dispatch worker.**
   `hotkeys/macos.rs` runs a dedicated thread (`kaydence-right-option-tap`)
   owning a `CGEventTap` at `kCGSessionEventTap` (`FlagsChanged | KeyDown`) and
   forwards reduced [`RightAltEdge`] events over an `mpsc` channel to a separate
   worker thread (`kaydence-right-option-dispatch`). The tap callback never runs
   on the AppKit/WebView main thread and never acquires runtime locks, protecting
   the `<= 50 ms` hotkey-to-capture budget and avoiding macOS tap timeouts.
2. **Explicit TCC preflight + fail-closed tap selection.** Before creating a
   tap, preflight `AXIsProcessTrusted()` and `CGPreflightListenEventAccess()`
   (neither triggers a surprise modal OS prompt):
   - If `AXIsProcessTrusted()` is true, create an active tap
     (`kCGEventTapOptionDefault`).
   - Else if `CGPreflightListenEventAccess()` is true, create a `ListenOnly`
     tap.
   - If neither is granted (or `IsSecureEventInputEnabled()` blocks tap startup),
     fail visibly with `MacHotkeyError::PermissionRequired` — never register an
     untrusted `ListenOnly` tap.
3. **Graceful fallback to TCC-free Carbon bindings (`Control+Space` / `F13`).**
   Carbon `RegisterEventHotKey` requires **zero** TCC permissions on macOS.
   `resolve_macos_hotkey_plan` selects `RightAlt` via the native listener when
   TCC preflight passes, and gracefully falls back to `Control+Space` (primary
   fallback) or `F13` (secondary fallback) when TCC is not yet granted so a user
   can test dictation on first launch while onboarding guides Accessibility.
4. **Automatic timeout recovery.** When macOS sends
   `kCGEventTapDisabledByTimeout` (`0xFFFFFFFE`) or
   `kCGEventTapDisabledByUserInput` (`0xFFFFFFFF`), the callback immediately
   calls `CGEventTapEnable(tap, true)` and resets any mid-hold tracker state so
   a transient stall cannot leave capture stuck open or kill the hotkey for the
   rest of the session.
5. **Pure Right-Option + Option-symbol chord reducer (`MacRightOptionTracker`).**
   - Distinguishes Right Option (`kVK_RightOption = 0x3D` +
     `NX_DEVICERALTKEYMASK = 0x0000_0040` / `kCGEventFlagMaskAlternate = 0x0008_0000`)
     from Left Option (`kVK_Option = 0x3A`, `NX_DEVICELALTKEYMASK = 0x0000_0020`).
   - Tracks Shift (`0x38` / `0x3C` / `kCGEventFlagMaskShift`) at press time to
     distinguish primary `RightAlt` from `Shift+RightAlt` Raw-override.
   - Any non-modifier `KeyDown` while Right Option is held emits
     `RightAltEdge::Chord` once and returns the `CGEventRef` untouched to macOS:
     Option-symbol typing (`⌥e`, `⌥c`, `⌥3`, `⌥-`) passes straight to the
     focused app while `CaptureCoordinator` discards holds `< 250 ms` (or
     finalizes holds `>= 250 ms` so bumped keys mid-sentence never lose speech).
   - **Privacy (Non-negotiable #1 / ADR-0022 §5):** Keycodes are reduced in
     memory to `{RightOptionDown(shift), RightOptionUp, Chord}` and dropped;
     character identities are never read, stored, logged, or transmitted.

## Alternatives considered

- **`NSEvent::addGlobalMonitorForEventsMatchingMask`.** Rejected: runs on the
  main AppKit thread, does not fire while Kaydence itself holds focus (requiring
  a duplicate local monitor), and cannot re-enable after tap timeouts.
- **`IOHIDManager` (`kHIDUsage_KeyboardRightAlt = 0xE6`).** Rejected as primary:
  requires a separate mandatory Input Monitoring TCC toggle in addition to
  Accessibility, doubling first-run friction.
- **Unchecked `kCGEventTapOptionListenOnly`.** Rejected: empirically proven on
  macOS 27.2.1 to return non-null when untrusted, causing a silently dead hotkey.

## Consequences

- macOS gets a native, jitter-free Right-Option and Shift+Right-Option listener
  with seamless Option-symbol typing and automatic tap-timeout recovery.
- First-run builds without Accessibility permission fail honestly and expose an
  immediate TCC-free fallback (`Control+Space` / `F13`) instead of dead air.
- Stable Developer ID signing (D5) remains required so Accessibility grants
  persist across app updates.
