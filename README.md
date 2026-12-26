# Kaydence (working title — domain: kaydence.io)

Kaydence transcribes speech locally on macOS, Windows and Linux. Press your
dictation shortcut, speak and release to send the final words to a text
field. Toggle mode uses a second press to finish. If the destination changes,
check Kaydence for held text before trying again.

**Desktop pilot.** The app can run Whisper offline with a verified model.
Live drafts are optional. Predictive completion remains a separate proposal.

## Try your first sentence

1. Open a desktop build with Whisper enabled. In **Dictate** choose **Whisper
   Base · English**, then **Import local model**. Select `ggml-base.en-q5_1.bin`
   from a trusted copy or use the [pinned model file](https://huggingface.co/ggerganov/whisper.cpp/resolve/c521a4b02f422512d734391fdf08bb08c0862f68/ggml-base.en-q5_1.bin).
   Kaydence checks the [registry checksum](models/registry.json) and starts
   the engine. In-app downloads require a build with `model-download`.
2. Use the system input or choose a microphone under **Input**. This choice
   applies to practice and dictation until you quit Kaydence. If the device
   disconnects, reconnect it or choose another input. On Linux, only
   named ALSA hardware is offered separately. Choose **System default**
   for routes managed by PulseAudio or PipeWire.
   Select **Try mic**, say “Send the notes on Friday,” then select **Finish**.
   Practice uses a temporary recording and ends after 30 seconds. It leaves
   the text out of history and other apps. **Cancel** ends the practice early.
3. Open **System Doctor** and check the microphone and shortcut. Return to
   **Dictate**, focus a blank note in a text editor and try the displayed
   shortcut. Check that the sentence arrives once. With recording paused,
   the input stays open and Kaydence discards the paused audio.

| Desktop | What to check |
| --- | --- |
| macOS | Check Microphone and Accessibility for this copy of Kaydence. If the preferred shortcut is unavailable, use the registered shortcut shown in the app. |
| Windows | Use a regular text editor in the same Windows session. “Sent this session” records an observed insertion. Other applications can behave differently. |
| Linux | On Omarchy with Hyprland, review the [example bindings](apps/desktop/linux/omarchy/kaydence-bindings.lua) for hold and toggle. With the app running, `kaydence-ctl record status` should report `idle` before a test. Other desktops need their own shortcut and insertion checks. |

## Choose what you see

Use the sample in **Listening view** to try the five styles. **Words** fades
in new text, **Phrases** groups it, **Focus** shows the latest five words
and **Split** separates repeated words from the changing ending. **Compact**
shows an indicator and hides the words.

For a live preview, choose a text style with Whisper Base and turn on
**Live drafts · this window**. Drafts can change as you speak. Only the
final pass can insert text. [ADR-0028](docs/decisions/0028-local-dictation-preview.md)
describes how the preview is isolated from delivery.

## Keep words in the intended window

Start in the window where the text belongs. A change detected at release,
during a live draft or before insertion stops automatic delivery. If **Retry
in 5s** is available, return to the original window and field during the
countdown. After a restart or when Kaydence cannot identify the window, use
**Copy**. Check for partial text first. Two fields or browser tabs can share
a window, so check the destination before speaking.

In **History & Settings → Privacy & recovery**, choose **Block insertion**
if the receiving app cannot identify its field reliably. The default **Send
with a warning** can allow an unverified field in the original window.
A known protected field blocks insertion in either mode. Keep only text you
intend to recover. Use [the desktop checklist](tests/inject_matrix.md) with
a blank note before trying an unfamiliar editor.

**Conductor is a local practice screen.** It evaluates sample commands and
records practice choices locally. It has no command runner or live remote
connection. Use sample text without credentials or other private content.

## Development
- Read the [project rules](AGENTS.md) and [product requirements](docs/PRD.md).
- See [the toolchain](SCAFFOLD.md) and [architecture decisions](docs/decisions/).
- The [kickoff](prompts/KICKOFF.md) and [build loop](prompts/BUILD-LOOP.md)
  describe the development workflow.

## Privacy, plainly
- **No telemetry.** There is no analytics beacon, product-usage feed, or hidden
  crash uploader in the app.
- **No account.** Core dictation does not require signup, login, sync, or a
  vendor identity.
- **No cloud screen capture, ever.** Kaydence may only read local context when
  you explicitly enable it, and cloud screenshot/screen-stream features are
  permanently out of scope.
- **No default network egress.** Model downloads, BYOK ASR/cleanup, update
  checks, and Relay/Harbor-style services must be explicit, user-enabled paths
  with reviewed endpoints. The source gate is `bash scripts/audit-network.sh --check`.
- **Your history is on your machine.** By default, Kaydence removes the working
  audio file after confirmed delivery. Held or failed sessions can retain audio
  for recovery. Text history has its own retention setting. If a protected field
  stops delivery and a temporary recovery choice appears, use **Keep held**
  within 15 seconds to keep the text in memory for this session. Discard
  clears it. Quitting ends temporary recovery.
- **Context is memory-only.** Optional local context reading and local OCR are
  off by default, blocked for secure fields, never written to disk, and never
  transmitted (ADR-0006).

The release privacy gate is `bash scripts/check-privacy-posture.sh --check`.

## Status
P1 is active. Offline replay tests exercise the recognizer. Platform
qualification also requires a real microphone, shortcut, focus change and
delivery check on each supported desktop. Use disposable, non-sensitive
text and [the injection checklist](tests/inject_matrix.md) for that work.
