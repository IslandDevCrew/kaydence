# ADR-0029 · Verify the destination window and separate device listing from capture

- **Status:** Accepted
- **Date:** 2026-12-26
- **Approval:** The owner approved ADR-0029 on 2026-12-30 for the implementation reviewed at `edb32df`.
- **PRD items affected:** P0-1, P0-3, P0-4, P0-7, P0-8, P1-1a

## Context

Two documents can share one application ID. Resolving the window only when sending lets words land in the other document. The Mac pilot also spent more than 20 seconds in “Checking input…” before any recording. Sampling the application and reading the pinned CPAL backend showed that listing formats and constructing a device description can configure a Core Audio unit. The user had only asked to see input names.

## Decision

Keep the original native window in memory from the beginning of a recording and read only hardware metadata when listing or selecting a Mac input.

The application guard remains in force. On macOS, compare the Accessibility window by Core Foundation equality. On Windows, require the same foreground window handle and owning process. On Hyprland, require the same window address and process. Check at key release, while showing live drafts and immediately before insertion. Preserve ordinary text for review on mismatch. Require a matching original window for a timed Held retry. Once the in-memory identity is unavailable, offer Copy only. Keep no window titles, field contents, screenshots or window handles in logs, history or settings.

Use the existing locked objc2 Core Audio and Core Foundation libraries on macOS for input stream metadata, display names and device UIDs. Both are already in the compiled CPAL dependency graph at 0.3.2 under a choice of Zlib, Apache 2.0 or MIT. List devices only on an explicit request. Retain a selected endpoint only until the app quits. Open a capture stream only when the user starts recording. Preserve clipboard, recording, network and model defaults.

## Alternatives considered

An app ID alone cannot distinguish two windows. A title can reveal document content and change while typing. Persisted window identifiers can point at unrelated windows after restart. A timeout alone would hide a blocked audio call and leave work running. Changing the system microphone would affect every app. A second audio framework or package upgrade would increase the compatibility and verification burden.

## Consequences

A desktop with no reliable window signal will hold the words. Two tabs or fields in a single native window can still share its identity. The separate secure-field checks and per-send guards remain necessary. Native checks cannot make focus and keyboard delivery atomic. An operating system can also recycle an identifier or hide a document switch. Test two windows, two applications, a protected field, input disconnection and a full restart on each desktop before promotion. No merge, signature, release or permission grant is part of this decision.


## Review scope at edb32df4078ef718a54a448f24a6ff953a3ccc2d

The Mac app keeps the Accessibility references on a single worker thread. The recording start and later snapshots wait at most 20 and 45 ms for a reply from that worker, respectively. If the native identity cannot be confirmed, the safe path is Held. Once a mismatch has been observed, moving back cannot re-enable automatic typing for that recording. Retrying it is a separate action. A native input gate keyed to the recording stops accepting frames independently of window queries and audio-device teardown. The ordinary opaque-field preference remains separate from the window check. A stricter preference is selectable. Neither preference permits insertion into a field known to be secure.
