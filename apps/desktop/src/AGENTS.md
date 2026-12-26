# apps/desktop/src/ — React Frontend (Presentation Only)

## Owns
Five calm, local-first surfaces over one token contract (`styles.css`):
1. **Live 10-State Capsule HUD (`components/CapsuleHud.tsx`)**: non-focus-stealing dictation strip subscribed to `kaydence://session-state` (`idle`, `arming`, `listening`, `processing`, `delivered`, `held` 1-click recovery, `refused` 15s RAM-only secure-field guard, `permission_needed`, `error`, `model_loading`).
2. **Calm Home (`views/HomeView.tsx`)**: 900x600-optimized desk answering readiness, hold key, cleanup dial (`Raw | Light Span-CRF <50ms | Full`), held recovery, and latest utterances.
3. **Personal Lexicon (`views/LexiconView.tsx`)**: renamed from Voiceprint (D4) with an explicit *Text-Only · Zero Biometric Data* contract.
4. **System Doctor (`views/DoctorView.tsx`)**: OS permission deep links, platform hotkey backend status (`CGEventTap`, Win32 Raw Input, Hyprland `kaydence-ctl`), and zero-PII redacted diagnostics export (D10, D11).
5. **Conductor Confirm Gate (`views/ConductorGateView.tsx`) & History/Settings (`views/HistorySettingsView.tsx`)**. Conductor is local practice. Evaluate examples and record a redacted practice decision only. Never imply that commands execute, hosts connect or speech approves. Clear a pending confirmation on edits, blur or cancellation. Keep the physical hold separate from the dictation shortcut. History exposes the verified-window field policy and temporary audio status.

## Hard Rules
- No business logic, no text transformation, no external network or CDN fonts.
- Strict TypeScript (`no-explicit-any`), zero hex literals outside `styles.css` (`scripts/check-design-tokens.sh`), zero network primitives (`scripts/audit-network.sh`).
- Full Light (`#f4f7f7` Warm Porcelain) + Dark (`#060e11` Tactile Acoustic Slate) parity, WCAG >= 4.5:1 text, >= 3.0:1 control borders, ADR-0018/0019 derived inks, ADR-0020 `--focus-ring`, and native `components/Modal` focus custody.
