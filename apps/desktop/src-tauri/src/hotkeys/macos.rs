//! macOS Right-Option modifier-only hotkey listener & TCC fallback (ADR-0025).
//!
//! Carbon `RegisterEventHotKey` (used by `global-hotkey` 0.8) cannot register
//! bare modifier keys (`Unknown scancode for AltRight`). Additionally, an
//! empirical probe on Apple M5 Pro (`macOS 27.2.1`, Build `26B131`) proved that
//! `CGEventTapCreate(..., ListenOnly, ...)` returns a deceptive non-null
//! `CFMachPortRef` even when TCC permission is denied — creating a silently
//! dead hotkey unless gated by explicit TCC preflight (`AXIsProcessTrusted` /
//! `CGPreflightListenEventAccess`).
//!
//! Architecture:
//! - Pure, cross-platform [`MacRightOptionTracker`] and [`resolve_macos_hotkey_plan`]
//!   are compiled and unit-tested on every OS.
//! - On macOS, [`spawn_right_option_listener`] preflights TCC first, creates a
//!   session `CGEventTap` (`kCGEventTapOptionDefault` when Accessibility is
//!   trusted, sharing `inject/macos.rs`'s grant) on a dedicated `CFRunLoop`
//!   thread, auto-recovers from `kCGEventTapDisabledByTimeout`, cancels
//!   dictation via [`RightAltEdge::Chord`] whenever another key is pressed
//!   while holding Right Option (so Option-symbol typing like `⌥e`, `⌥3`, `⌥-`
//!   passes straight through), and falls back gracefully to `Control+Space` /
//!   `F13` when TCC is not yet granted.
//! - Privacy (Non-negotiable #1 / ADR-0022 §5): keycodes are reduced in memory
//!   to `{Down(shift), Up, Chord}` and immediately discarded; key identities
//!   never leave [`MacRightOptionTracker`].

use super::raw_key::RightAltEdge;

/// Primary TCC-free Carbon fallback binding on macOS when Accessibility / Input
/// Monitoring has not been granted yet (ADR-0025).
pub const MACOS_TCC_FALLBACK_PRIMARY: &str = "Control+Space";
/// Secondary TCC-free Carbon fallback binding if `Control+Space` conflicts with
/// Spotlight or input-source switching.
pub const MACOS_TCC_FALLBACK_SECONDARY: &str = "F13";

/// macOS virtual keycodes (`Events.h`, `kVK_*`) needed by the reducer.
pub mod mac_vk {
    pub const COMMAND: u16 = 0x37;
    pub const SHIFT: u16 = 0x38;
    pub const CAPS_LOCK: u16 = 0x39;
    pub const OPTION: u16 = 0x3A;
    pub const CONTROL: u16 = 0x3B;
    pub const RIGHT_SHIFT: u16 = 0x3C;
    pub const RIGHT_OPTION: u16 = 0x3D;
    pub const RIGHT_CONTROL: u16 = 0x3E;
    pub const FUNCTION: u16 = 0x3F;
    pub const RIGHT_COMMAND: u16 = 0x36;
}

/// CoreGraphics & IOKit modifier flag masks (`CGEventFlags`).
pub mod mac_flags {
    pub const SHIFT: u64 = 0x0002_0000;
    pub const CONTROL: u64 = 0x0004_0000;
    pub const ALTERNATE: u64 = 0x0008_0000;
    pub const COMMAND: u64 = 0x0010_0000;
    /// Device-dependent Left Option bit inside `CGEventFlags` (`NX_DEVICELALTKEYMASK`).
    pub const DEVICE_LEFT_ALT: u64 = 0x0000_0020;
    /// Device-dependent Right Option bit inside `CGEventFlags` (`NX_DEVICERALTKEYMASK`).
    pub const DEVICE_RIGHT_ALT: u64 = 0x0000_0040;
}

/// Snapshot of macOS TCC & Secure Event Input readiness (pure value so policy
/// decisions are deterministically unit-tested on every OS).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MacTccPreflight {
    /// `AXIsProcessTrusted()` — required for active `CGEventTapOptionDefault`
    /// and shared with `inject/macos.rs` native `AXSelectedText` insertion.
    pub accessibility_trusted: bool,
    /// `CGPreflightListenEventAccess()` — Input Monitoring listen-only grant.
    pub listen_event_trusted: bool,
    /// `IsSecureEventInputEnabled()` — true while a password field or Terminal
    /// Secure Keyboard Entry has locked out session keyboard taps.
    pub secure_input_active: bool,
}

impl MacTccPreflight {
    /// True when at least one TCC grant allows a `CGEventTap` to actually
    /// receive global keyboard events (preventing the `ListenOnly` non-null
    /// silent-death trap observed on macOS 27.2.1).
    pub fn can_tap_right_option(self) -> bool {
        self.accessibility_trusted || self.listen_event_trusted
    }
}

/// Which macOS tap mode to open after TCC preflight succeeds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MacTapMode {
    /// `kCGEventTapOptionDefault` — preferred; fails closed in the OS and reuses
    /// the Accessibility grant Kaydence already requires for text injection.
    ActiveSession,
    /// `kCGEventTapOptionListenOnly` — used only when `listen_event_trusted` is
    /// explicitly true while Accessibility is still ungranted.
    ListenOnlySession,
}

/// Result of resolving a requested binding on macOS against live TCC readiness.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MacHotkeyPlan {
    /// Serve `RightAlt` (and `Shift+RightAlt`) via the dedicated `CGEventTap`.
    NativeRightOption { mode: MacTapMode },
    /// Serve a standard non-modifier binding (`F13`, `Control+Space`, etc.) via
    /// `tauri-plugin-global-shortcut` (Carbon `RegisterEventHotKey`, zero TCC).
    CarbonShortcut { binding: String },
    /// `RightAlt` was requested while TCC permission is not yet granted: degrade
    /// gracefully to TCC-free Carbon fallback bindings (`Control+Space` → `F13`)
    /// with an explicit user-facing explanation (never silently dead).
    FallbackUntilTccGranted {
        requested: String,
        fallback_primary: &'static str,
        fallback_secondary: &'static str,
        reason: String,
    },
}

/// Decide how macOS should serve `requested_binding` given `tcc`. Pure.
pub fn resolve_macos_hotkey_plan(requested_binding: &str, tcc: MacTccPreflight) -> MacHotkeyPlan {
    let is_right_option = matches!(
        requested_binding.trim(),
        "RightAlt" | "AltRight" | "RightOption" | "Shift+RightAlt" | "Shift+AltRight"
    );
    if !is_right_option {
        return MacHotkeyPlan::CarbonShortcut {
            binding: requested_binding.trim().to_string(),
        };
    }

    if tcc.accessibility_trusted {
        MacHotkeyPlan::NativeRightOption {
            mode: MacTapMode::ActiveSession,
        }
    } else if tcc.listen_event_trusted {
        MacHotkeyPlan::NativeRightOption {
            mode: MacTapMode::ListenOnlySession,
        }
    } else {
        MacHotkeyPlan::FallbackUntilTccGranted {
            requested: requested_binding.trim().to_string(),
            fallback_primary: MACOS_TCC_FALLBACK_PRIMARY,
            fallback_secondary: MACOS_TCC_FALLBACK_SECONDARY,
            reason: "macOS Right Option requires Accessibility permission (System Settings -> \
                     Privacy & Security -> Accessibility); falling back to TCC-free \
                     Control+Space / F13 until granted"
                .to_string(),
        }
    }
}

/// Errors produced by the macOS Right-Option listener.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum MacHotkeyError {
    #[error(
        "macOS Right-Option hotkey requires Accessibility permission; \
         use {fallback_primary} or {fallback_secondary} until granted"
    )]
    PermissionRequired {
        fallback_primary: &'static str,
        fallback_secondary: &'static str,
    },
    #[error("macOS Secure Event Input is currently active; modifier tap deferred")]
    SecureInputActive,
    #[error("macOS Right-Option CGEventTap setup failed: {0}")]
    Setup(String),
}

/// Decoded minimal fields of one CoreGraphics keyboard event. No character or
/// unicode payload is ever read from `CGEventRef`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MacTapEvent {
    /// `kCGEventFlagsChanged` with virtual keycode and `CGEventFlags`.
    FlagsChanged { keycode: u16, flags: u64 },
    /// `kCGEventKeyDown` (non-modifier or modifier key press).
    KeyDown { keycode: u16, autorepeat: bool },
    /// `kCGEventTapDisabledByTimeout` or `kCGEventTapDisabledByUserInput`.
    TapInterrupted,
}

/// Pure stateful reducer turning macOS `FlagsChanged` + `KeyDown` events into
/// [`RightAltEdge`] transitions (`Down { shift }`, `Chord`, `Up`).
#[derive(Debug, Default)]
pub struct MacRightOptionTracker {
    held: bool,
    chorded: bool,
    shift_down: bool,
}

impl MacRightOptionTracker {
    pub fn is_held(&self) -> bool {
        self.held
    }

    pub fn feed(&mut self, event: MacTapEvent) -> Option<RightAltEdge> {
        match event {
            MacTapEvent::FlagsChanged { keycode, flags } => {
                self.shift_down = (flags & mac_flags::SHIFT) != 0;

                if keycode == mac_vk::RIGHT_OPTION {
                    let right_down = if (flags
                        & (mac_flags::DEVICE_RIGHT_ALT | mac_flags::DEVICE_LEFT_ALT))
                        != 0
                    {
                        (flags & mac_flags::DEVICE_RIGHT_ALT) != 0
                    } else {
                        (flags & mac_flags::ALTERNATE) != 0
                    };
                    return self.transition_right_option(right_down);
                }

                // If flags report Alternate completely cleared while we believed
                // Right Option was held (e.g. missed release across app switch),
                // close the hold cleanly so capture cannot stick open.
                if self.held && (flags & mac_flags::ALTERNATE) == 0 {
                    self.held = false;
                    return Some(RightAltEdge::Up);
                }
                None
            }
            MacTapEvent::KeyDown {
                keycode,
                autorepeat,
            } => {
                if !self.held || self.chorded || autorepeat || is_mac_modifier(keycode) {
                    return None;
                }
                // Option+key symbol typing (`⌥e`, `⌥c`, `⌥3`, `⌥-`) or shortcut:
                // mark chorded once so CaptureCoordinator cancels < 250 ms holds
                // (or finalizes >= 250 ms speech) while the event passes through.
                self.chorded = true;
                Some(RightAltEdge::Chord)
            }
            MacTapEvent::TapInterrupted => {
                // Tap was disabled by timeout/user-input and just re-enabled:
                // close any in-flight hold cleanly so audio never hangs open.
                if self.held {
                    self.held = false;
                    self.chorded = false;
                    Some(RightAltEdge::Up)
                } else {
                    None
                }
            }
        }
    }

    fn transition_right_option(&mut self, down: bool) -> Option<RightAltEdge> {
        match (self.held, down) {
            (false, true) => {
                self.held = true;
                self.chorded = false;
                Some(RightAltEdge::Down {
                    shift: self.shift_down,
                })
            }
            (true, true) => None,
            (true, false) => {
                self.held = false;
                Some(RightAltEdge::Up)
            }
            (false, false) => None,
        }
    }
}

fn is_mac_modifier(keycode: u16) -> bool {
    matches!(
        keycode,
        mac_vk::COMMAND
            | mac_vk::RIGHT_COMMAND
            | mac_vk::SHIFT
            | mac_vk::RIGHT_SHIFT
            | mac_vk::CAPS_LOCK
            | mac_vk::OPTION
            | mac_vk::RIGHT_OPTION
            | mac_vk::CONTROL
            | mac_vk::RIGHT_CONTROL
            | mac_vk::FUNCTION
    )
}

#[cfg(target_os = "macos")]
mod platform {
    use super::{
        resolve_macos_hotkey_plan, MacHotkeyError, MacHotkeyPlan, MacRightOptionTracker,
        MacTapEvent, MacTapMode, MacTccPreflight,
    };
    use crate::hotkeys::raw_key::RightAltEdge;
    use std::ffi::c_void;
    use std::ptr;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{mpsc, Arc};
    use std::thread::JoinHandle;
    use std::time::Instant;

    type Boolean = u8;
    type CFIndex = isize;
    type CFMachPortRef = *mut c_void;
    type CFRunLoopRef = *mut c_void;
    type CFRunLoopSourceRef = *mut c_void;
    type CFStringRef = *const c_void;
    type CFTypeRef = *const c_void;
    type CGEventFlags = u64;
    type CGEventMask = u64;
    type CGEventRef = *mut c_void;
    type CGEventTapLocation = u32;
    type CGEventTapOptions = u32;
    type CGEventTapPlacement = u32;
    type CGEventTapProxy = *mut c_void;
    type CGEventType = u32;
    type CGEventField = u32;

    const CG_SESSION_EVENT_TAP: CGEventTapLocation = 1;
    const CG_HEAD_INSERT_EVENT_TAP: CGEventTapPlacement = 0;
    const CG_TAP_OPTION_DEFAULT: CGEventTapOptions = 0;
    const CG_TAP_OPTION_LISTEN_ONLY: CGEventTapOptions = 1;

    const CG_EVENT_KEY_DOWN: CGEventType = 10;
    const CG_EVENT_FLAGS_CHANGED: CGEventType = 12;
    const CG_EVENT_TAP_DISABLED_BY_TIMEOUT: CGEventType = 0xFFFF_FFFE;
    const CG_EVENT_TAP_DISABLED_BY_USER_INPUT: CGEventType = 0xFFFF_FFFF;

    const CG_KEYBOARD_EVENT_AUTOREPEAT: CGEventField = 8;
    const CG_KEYBOARD_EVENT_KEYCODE: CGEventField = 9;

    type CGEventTapCallBack = unsafe extern "C" fn(
        proxy: CGEventTapProxy,
        event_type: CGEventType,
        event: CGEventRef,
        user_info: *mut c_void,
    ) -> CGEventRef;

    #[link(name = "ApplicationServices", kind = "framework")]
    extern "C" {
        fn AXIsProcessTrusted() -> Boolean;
        fn CGPreflightListenEventAccess() -> bool;
        fn CGEventTapCreate(
            tap: CGEventTapLocation,
            place: CGEventTapPlacement,
            options: CGEventTapOptions,
            events_of_interest: CGEventMask,
            callback: CGEventTapCallBack,
            user_info: *mut c_void,
        ) -> CFMachPortRef;
        fn CGEventTapEnable(tap: CFMachPortRef, enable: bool);
        fn CGEventGetFlags(event: CGEventRef) -> CGEventFlags;
        fn CGEventGetIntegerValueField(event: CGEventRef, field: CGEventField) -> i64;
    }

    #[link(name = "Carbon", kind = "framework")]
    extern "C" {
        fn IsSecureEventInputEnabled() -> Boolean;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        static kCFRunLoopCommonModes: CFStringRef;
        fn CFMachPortCreateRunLoopSource(
            allocator: CFTypeRef,
            port: CFMachPortRef,
            order: CFIndex,
        ) -> CFRunLoopSourceRef;
        fn CFMachPortInvalidate(port: CFMachPortRef);
        fn CFRunLoopGetCurrent() -> CFRunLoopRef;
        fn CFRunLoopAddSource(rl: CFRunLoopRef, source: CFRunLoopSourceRef, mode: CFStringRef);
        fn CFRunLoopRemoveSource(rl: CFRunLoopRef, source: CFRunLoopSourceRef, mode: CFStringRef);
        fn CFRunLoopRun();
        fn CFRunLoopStop(rl: CFRunLoopRef);
        fn CFRelease(cf: CFTypeRef);
    }

    /// App-side consumer of Right-Option edges (mirrors Windows `RightAltSink`).
    pub trait RightOptionSink: Send + Sync + 'static {
        /// Fast, non-blocking check whether Kaydence currently owns this hold.
        fn owns(&self, shift: bool) -> bool;
        /// Deliver an owned edge on the dedicated dispatch worker thread.
        fn deliver(&self, edge: RightAltEdge, at: Instant);
    }

    /// Non-prompting TCC & Secure Event Input preflight on macOS.
    pub fn preflight_tcc() -> MacTccPreflight {
        unsafe {
            MacTccPreflight {
                accessibility_trusted: AXIsProcessTrusted() != 0,
                listen_event_trusted: CGPreflightListenEventAccess(),
                secure_input_active: IsSecureEventInputEnabled() != 0,
            }
        }
    }

    struct TapContext {
        tap: AtomicUsize,
        tracker: MacRightOptionTracker,
        owned_hold: bool,
        sink: Arc<dyn RightOptionSink>,
        edges: mpsc::Sender<(RightAltEdge, Instant)>,
        reenable_count: AtomicUsize,
    }

    /// Handle owning the dedicated `CFRunLoop` tap thread; stops cleanly on drop.
    pub struct RightOptionHandle {
        run_loop: usize,
        tap_thread: Option<JoinHandle<()>>,
    }

    impl RightOptionHandle {
        pub fn stop(&mut self) {
            if self.run_loop != 0 {
                unsafe {
                    CFRunLoopStop(self.run_loop as CFRunLoopRef);
                }
                self.run_loop = 0;
            }
            if let Some(handle) = self.tap_thread.take() {
                let _ = handle.join();
            }
        }
    }

    impl Drop for RightOptionHandle {
        fn drop(&mut self) {
            self.stop();
        }
    }

    /// Spawn the dedicated-thread Right-Option `CGEventTap` after verifying TCC
    /// readiness (refusing the `ListenOnly` non-null silent-death trap).
    pub fn spawn_right_option_listener(
        sink: Arc<dyn RightOptionSink>,
    ) -> Result<RightOptionHandle, MacHotkeyError> {
        let tcc = preflight_tcc();
        let mode = match resolve_macos_hotkey_plan("RightAlt", tcc) {
            MacHotkeyPlan::NativeRightOption { mode } => mode,
            MacHotkeyPlan::FallbackUntilTccGranted {
                fallback_primary,
                fallback_secondary,
                ..
            } => {
                return Err(MacHotkeyError::PermissionRequired {
                    fallback_primary,
                    fallback_secondary,
                });
            }
            MacHotkeyPlan::CarbonShortcut { .. } => {
                return Err(MacHotkeyError::Setup(
                    "unexpected Carbon plan for RightAlt".to_string(),
                ));
            }
        };

        let (edge_tx, edge_rx) = mpsc::channel::<(RightAltEdge, Instant)>();
        let worker_sink = Arc::clone(&sink);
        std::thread::Builder::new()
            .name("kaydence-right-option-dispatch".into())
            .spawn(move || {
                for (edge, at) in edge_rx {
                    worker_sink.deliver(edge, at);
                }
            })
            .map_err(|err| MacHotkeyError::Setup(err.to_string()))?;

        let (ready_tx, ready_rx) = mpsc::channel::<Result<usize, MacHotkeyError>>();
        let tap_thread = std::thread::Builder::new()
            .name("kaydence-right-option-tap".into())
            .spawn(move || run_tap_loop(mode, sink, edge_tx, ready_tx))
            .map_err(|err| MacHotkeyError::Setup(err.to_string()))?;

        let run_loop = ready_rx
            .recv()
            .map_err(|_| MacHotkeyError::Setup("tap thread exited during startup".into()))??;

        Ok(RightOptionHandle {
            run_loop,
            tap_thread: Some(tap_thread),
        })
    }

    fn run_tap_loop(
        mode: MacTapMode,
        sink: Arc<dyn RightOptionSink>,
        edge_tx: mpsc::Sender<(RightAltEdge, Instant)>,
        ready_tx: mpsc::Sender<Result<usize, MacHotkeyError>>,
    ) {
        let options = match mode {
            MacTapMode::ActiveSession => CG_TAP_OPTION_DEFAULT,
            MacTapMode::ListenOnlySession => CG_TAP_OPTION_LISTEN_ONLY,
        };
        let mask: CGEventMask = (1_u64 << CG_EVENT_FLAGS_CHANGED) | (1_u64 << CG_EVENT_KEY_DOWN);

        let mut ctx = Box::new(TapContext {
            tap: AtomicUsize::new(0),
            tracker: MacRightOptionTracker::default(),
            owned_hold: false,
            sink,
            edges: edge_tx,
            reenable_count: AtomicUsize::new(0),
        });
        let ctx_ptr: *mut TapContext = &mut *ctx;

        unsafe {
            let tap = CGEventTapCreate(
                CG_SESSION_EVENT_TAP,
                CG_HEAD_INSERT_EVENT_TAP,
                options,
                mask,
                tap_callback,
                ctx_ptr.cast::<c_void>(),
            );
            if tap.is_null() {
                let _ = ready_tx.send(Err(MacHotkeyError::Setup(
                    "CGEventTapCreate returned null despite passing TCC preflight".into(),
                )));
                return;
            }
            ctx.tap.store(tap as usize, Ordering::Release);

            let source = CFMachPortCreateRunLoopSource(ptr::null(), tap, 0);
            if source.is_null() {
                CFMachPortInvalidate(tap);
                CFRelease(tap.cast::<c_void>());
                let _ = ready_tx.send(Err(MacHotkeyError::Setup(
                    "CFMachPortCreateRunLoopSource returned null".into(),
                )));
                return;
            }

            let rl = CFRunLoopGetCurrent();
            CFRunLoopAddSource(rl, source, kCFRunLoopCommonModes);
            CGEventTapEnable(tap, true);

            let _ = ready_tx.send(Ok(rl as usize));
            CFRunLoopRun();

            CFRunLoopRemoveSource(rl, source, kCFRunLoopCommonModes);
            CFRelease(source.cast::<c_void>());
            CFMachPortInvalidate(tap);
            CFRelease(tap.cast::<c_void>());
        }
    }

    unsafe extern "C" fn tap_callback(
        _proxy: CGEventTapProxy,
        event_type: CGEventType,
        event: CGEventRef,
        user_info: *mut c_void,
    ) -> CGEventRef {
        if user_info.is_null() {
            return event;
        }
        let ctx = &mut *(user_info.cast::<TapContext>());
        let at = Instant::now();

        let tap_event = match event_type {
            CG_EVENT_TAP_DISABLED_BY_TIMEOUT | CG_EVENT_TAP_DISABLED_BY_USER_INPUT => {
                let tap_ptr = ctx.tap.load(Ordering::Acquire) as CFMachPortRef;
                if !tap_ptr.is_null() {
                    CGEventTapEnable(tap_ptr, true);
                    ctx.reenable_count.fetch_add(1, Ordering::Relaxed);
                }
                Some(MacTapEvent::TapInterrupted)
            }
            CG_EVENT_FLAGS_CHANGED if !event.is_null() => {
                let keycode_raw = CGEventGetIntegerValueField(event, CG_KEYBOARD_EVENT_KEYCODE);
                let keycode = u16::try_from(keycode_raw).unwrap_or(u16::MAX);
                let flags = CGEventGetFlags(event);
                Some(MacTapEvent::FlagsChanged { keycode, flags })
            }
            CG_EVENT_KEY_DOWN if !event.is_null() => {
                let keycode_raw = CGEventGetIntegerValueField(event, CG_KEYBOARD_EVENT_KEYCODE);
                let keycode = u16::try_from(keycode_raw).unwrap_or(u16::MAX);
                let autorepeat =
                    CGEventGetIntegerValueField(event, CG_KEYBOARD_EVENT_AUTOREPEAT) != 0;
                Some(MacTapEvent::KeyDown {
                    keycode,
                    autorepeat,
                })
            }
            _ => None,
        };

        if let Some(ev) = tap_event {
            if let Some(edge) = ctx.tracker.feed(ev) {
                if let RightAltEdge::Down { shift } = edge {
                    ctx.owned_hold = ctx.sink.owns(shift);
                }
                if ctx.owned_hold {
                    let _ = ctx.edges.send((edge, at));
                }
                if edge == RightAltEdge::Up {
                    ctx.owned_hold = false;
                }
            }
        }

        // Never swallow events: Option-symbol typing (`⌥e`, `⌥3`, `⌥-`) and
        // system shortcuts continue uninterrupted while Chord cancels capture.
        event
    }
}

#[cfg(target_os = "macos")]
pub use platform::{
    preflight_tcc, spawn_right_option_listener, RightOptionHandle, RightOptionSink,
};

#[cfg(test)]
mod tests {
    use super::*;

    fn right_opt_down(shift: bool) -> MacTapEvent {
        let mut flags = mac_flags::ALTERNATE | mac_flags::DEVICE_RIGHT_ALT;
        if shift {
            flags |= mac_flags::SHIFT;
        }
        MacTapEvent::FlagsChanged {
            keycode: mac_vk::RIGHT_OPTION,
            flags,
        }
    }

    fn right_opt_up(shift: bool) -> MacTapEvent {
        let mut flags = 0;
        if shift {
            flags |= mac_flags::SHIFT;
        }
        MacTapEvent::FlagsChanged {
            keycode: mac_vk::RIGHT_OPTION,
            flags,
        }
    }

    #[test]
    fn right_option_hold_emits_down_and_up_ignoring_left_option() {
        let mut tracker = MacRightOptionTracker::default();
        // Left Option down/up must never trigger Right Option.
        assert_eq!(
            tracker.feed(MacTapEvent::FlagsChanged {
                keycode: mac_vk::OPTION,
                flags: mac_flags::ALTERNATE | mac_flags::DEVICE_LEFT_ALT,
            }),
            None
        );
        assert_eq!(
            tracker.feed(MacTapEvent::FlagsChanged {
                keycode: mac_vk::OPTION,
                flags: 0,
            }),
            None
        );

        assert_eq!(
            tracker.feed(right_opt_down(false)),
            Some(RightAltEdge::Down { shift: false })
        );
        assert_eq!(tracker.feed(right_opt_up(false)), Some(RightAltEdge::Up));
    }

    #[test]
    fn shift_plus_right_option_selects_cleanup_override_role() {
        let mut tracker = MacRightOptionTracker::default();
        assert_eq!(
            tracker.feed(MacTapEvent::FlagsChanged {
                keycode: mac_vk::SHIFT,
                flags: mac_flags::SHIFT,
            }),
            None
        );
        assert_eq!(
            tracker.feed(right_opt_down(true)),
            Some(RightAltEdge::Down { shift: true })
        );
        assert_eq!(tracker.feed(right_opt_up(true)), Some(RightAltEdge::Up));
    }

    #[test]
    fn option_symbol_typing_emits_chord_once_so_short_hold_cancels_cleanly() {
        let mut tracker = MacRightOptionTracker::default();
        assert_eq!(
            tracker.feed(right_opt_down(false)),
            Some(RightAltEdge::Down { shift: false })
        );
        // User presses 'e' (0x0E) while holding Right Option to type an accent (`⌥e`).
        assert_eq!(
            tracker.feed(MacTapEvent::KeyDown {
                keycode: 0x0E,
                autorepeat: false,
            }),
            Some(RightAltEdge::Chord)
        );
        // Subsequent autorepeat or second key in the same hold does not emit duplicate Chord.
        assert_eq!(
            tracker.feed(MacTapEvent::KeyDown {
                keycode: 0x0E,
                autorepeat: true,
            }),
            None
        );
        assert_eq!(
            tracker.feed(MacTapEvent::KeyDown {
                keycode: 0x00,
                autorepeat: false,
            }),
            None
        );
        assert_eq!(tracker.feed(right_opt_up(false)), Some(RightAltEdge::Up));
    }

    #[test]
    fn tap_timeout_interruption_closes_in_flight_hold_instead_of_sticking() {
        let mut tracker = MacRightOptionTracker::default();
        assert_eq!(
            tracker.feed(right_opt_down(false)),
            Some(RightAltEdge::Down { shift: false })
        );
        assert!(tracker.is_held());
        assert_eq!(
            tracker.feed(MacTapEvent::TapInterrupted),
            Some(RightAltEdge::Up)
        );
        assert!(!tracker.is_held());
        // Idle interruption is a clean no-op.
        assert_eq!(tracker.feed(MacTapEvent::TapInterrupted), None);
    }

    #[test]
    fn tcc_fallback_plan_avoids_listen_only_silent_death_when_ungranted() {
        let ungranted = MacTccPreflight {
            accessibility_trusted: false,
            listen_event_trusted: false,
            secure_input_active: false,
        };
        assert_eq!(
            resolve_macos_hotkey_plan("RightAlt", ungranted),
            MacHotkeyPlan::FallbackUntilTccGranted {
                requested: "RightAlt".to_string(),
                fallback_primary: "Control+Space",
                fallback_secondary: "F13",
                reason: "macOS Right Option requires Accessibility permission (System Settings -> \
                         Privacy & Security -> Accessibility); falling back to TCC-free \
                         Control+Space / F13 until granted"
                    .to_string(),
            }
        );

        // Non-modifier bindings use Carbon directly even when TCC is ungranted.
        assert_eq!(
            resolve_macos_hotkey_plan("F13", ungranted),
            MacHotkeyPlan::CarbonShortcut {
                binding: "F13".to_string()
            }
        );

        // Once Accessibility is granted, active session tap is selected (zero extra TCC toggle).
        let ax_granted = MacTccPreflight {
            accessibility_trusted: true,
            listen_event_trusted: false,
            secure_input_active: false,
        };
        assert_eq!(
            resolve_macos_hotkey_plan("RightAlt", ax_granted),
            MacHotkeyPlan::NativeRightOption {
                mode: MacTapMode::ActiveSession
            }
        );
    }
}
