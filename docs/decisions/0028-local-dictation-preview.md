# ADR-0028 · Local dictation preview and recovery boundaries

- **Status:** Accepted
- **Date:** 2026-12-12
- **Approval:** The project owner approved this architecture on 2026-12-12 after reviewing the Listening Lab at `55b78e4`.
- **PRD items affected:** P0-3, P0-4, P0-6, P0-7, P1-1, P1-1a

## Context
The earlier single-pass design in ADR-0024 speeds up delivery after a key release. During recording the desktop only showed a listening indicator. The founder requested several choices for seeing a draft while speaking, while preserving the actual spoken words. The baseline also mixed elapsed and epoch time for recovery and put refused text in the ordinary held list.

## Decision
Keep ADR-0024’s authoritative final transcription path, including its long-utterance segmentation and retry rules. Allow a separate, optional CPU preview during capture using only the verified local Base.en Q5_1 artifact. This adds speculative passes only while the user opts in for this window. No new model, cloud service, surrounding text, analytics or permission. The existing local recovery file feeds a bounded rolling preview after samples have been written. Only the main WebView can receive previews, for an editable target in a known, unchanged app. Preview text never enters history, injection or prompts. A stopped capture cannot accept a late preview. Keep ordinary delivery independent of preview availability.

Offer compact, word, phrase, focus and split layouts. The split layout shows agreement across consecutive speech hypotheses. Both lines are still tentative. Reserve blue prediction and amber acceptance for ADR-0005. On macOS, use the existing AppKit bindings to read the frontmost bundle identifier and name without invoking System Events on every update. Fail closed if either is absent. The optional pinned view resizes the existing window and requests that it stay above other windows. It cannot guarantee compositor support or visibility over fullscreen spaces. A labeled fixture replay is independent of capture and account state.

Age transcript and audio retention from the database creation epoch. Keep elapsed capture timing in events. Reject incomplete multi-pass results for automatic delivery. Refusal metadata can leave the native store. Content can only be shared with the UI after explicit Keep. Separate Copy from successful insertion and preserve a failed recovery attempt.

## Alternatives considered
Typing tentative text would expose recognition mistakes to the focused app. Moving final recognition onto the preview worker would couple delivery to a slower CPU fallback. An extra permanent window would consume memory even when compact mode is unused.

## Consequences
The additional CPU decoder raises active memory and can contend with final recognition. The rolling window can revise or drop early words. A verified app match does not prove individual field identity. Screen sharing can expose visible text. Require measured draft lag, final latency, actual process footprint, negative controls and focus / close / reopen tests on each OS before promotion. ADR-0016 still governs ONNX. This decision approves the architecture. P1-G3 and P1-G4 still require their own evidence before release.
