//! Wayland virtual-keyboard keystroke channel (ADR-0013 ladder rung 2,
//! ADR-0023) — `zwp_virtual_keyboard_v1`, implemented by Hyprland (Omarchy),
//! Sway, and every wlroots compositor.
//!
//! Why this is the Omarchy primary path:
//! - **Rootless.** No `/dev/uinput` device permission, no udev rule, no daemon.
//!   (uinput stays as the explicit opt-in fallback for compositors without this
//!   protocol, e.g. GNOME/Mutter.)
//! - **Full Unicode, layout-independent.** We upload our own per-injection XKB
//!   keymap (`inject/xkb.rs`) in which each distinct character is one key, so
//!   emoji/CJK/RTL/combining marks type exactly — closing the "ASCII-only" gap
//!   the uinput backend carries.
//! - **Compositor-mediated.** Keys travel through the compositor's normal input
//!   path to whichever surface holds keyboard focus; the caller has already run
//!   the focus binding (Pitfall P9) and secure-field gate (#8) before we type.
//! - **K-11 physical modifier guard.** Hyprland bitwise-ORs modifier state across
//!   all physical and virtual keyboards on the seat. Before typing (and before
//!   each guarded batch), we check whether `SUPER`, `ALT`, or `CTRL` is
//!   physically held (waiting up to `MODIFIER_RELEASE_WAIT_BUDGET = 150 ms`
//!   before key 1). If a modifier stays held, typing aborts cleanly with a
//!   Held-eligible error so compositor keybinds never fire and 0 words drop.
//!
//! Privacy (#1): the keymap reveals which characters are typed, so it is written
//! to an anonymous sealed `memfd` — never a filesystem path — and the fd is
//! dropped as soon as the compositor has it. Nothing is persisted or transmitted.
#![cfg(target_os = "linux")]
#![allow(dead_code)]

use super::xkb::{plan_typing, MAX_KEYS_PER_KEYMAP};
use std::fmt;
use std::io::Write;
use std::os::fd::AsFd;
use std::time::{Duration, Instant};
use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::{wl_registry, wl_seat};
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle};
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::{
    zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1,
    zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1,
};

/// `wl_keyboard.keymap_format.xkb_v1`.
const KEYMAP_FORMAT_XKB_V1: u32 = 1;
const KEY_PRESSED: u32 = 1;
const KEY_RELEASED: u32 = 0;
/// Let clients apply a freshly uploaded keymap before the first key of a chunk.
/// Measured on Hyprland 0.56 (see ADR-0023 evidence); without a settle some
/// clients read the first key through their previous keymap.
const KEYMAP_SETTLE: Duration = Duration::from_millis(15);
/// Keys per guarded batch. Before each batch the delivery target is
/// re-checked (Pitfall P9 *during* delivery): if focus moved, typing stops, so
/// at most one batch can land in a window the user switched to mid-dictation.
/// Each batch ends with a round trip, so the compositor has *processed* it
/// before focus is checked again — a mere flush let three batches sit queued
/// in the compositor while focus moved (live-found 2026-09-26: 12 keys went
/// to the new window).
pub(super) const GUARD_EVERY: usize = 4;

/// Maximum bounded wait for physically held modifiers (`SUPER`/`ALT`/`CTRL`) to
/// release before key 1 is injected (K-11 guard; keeps latency well inside budget).
pub const MODIFIER_RELEASE_WAIT_BUDGET: Duration = Duration::from_millis(150);
/// Poll cadence while waiting for a physically held modifier to release.
pub const MODIFIER_POLL_INTERVAL: Duration = Duration::from_millis(15);

/// Physically held chord-capable modifiers that could combine with virtual keys
/// in compositors (such as Hyprland) that bitwise-OR modifier state across
/// keyboards on the seat (K-11).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct HeldModifiers {
    pub super_meta: bool,
    pub alt: bool,
    pub ctrl: bool,
}

impl HeldModifiers {
    /// True if any binding-dangerous modifier (`SUPER`, `ALT`, or `CTRL`) is down.
    pub fn any_dangerous(self) -> bool {
        self.super_meta || self.alt || self.ctrl
    }

    fn merge(self, other: Self) -> Self {
        Self {
            super_meta: self.super_meta || other.super_meta,
            alt: self.alt || other.alt,
            ctrl: self.ctrl || other.ctrl,
        }
    }
}

impl fmt::Display for HeldModifiers {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut names = Vec::with_capacity(3);
        if self.super_meta {
            names.push("SUPER");
        }
        if self.alt {
            names.push("ALT");
        }
        if self.ctrl {
            names.push("CTRL");
        }
        if names.is_empty() {
            f.write_str("none")
        } else {
            f.write_str(&names.join("+"))
        }
    }
}

/// Wait up to `budget` (polling every `poll_interval`) for `SUPER`/`ALT`/`CTRL`
/// to release. Returns in 0 ms when no dangerous modifier is held; returns
/// `Err(HeldModifiers)` if still held once `budget` elapses. Pure over closures.
pub fn wait_for_modifier_release(
    budget: Duration,
    poll_interval: Duration,
    probe: &mut dyn FnMut() -> HeldModifiers,
    sleep: &mut dyn FnMut(Duration),
) -> Result<(), HeldModifiers> {
    let mut current = probe();
    if !current.any_dangerous() {
        return Ok(());
    }
    let step = if poll_interval.is_zero() {
        Duration::from_millis(1)
    } else {
        poll_interval
    };
    let mut waited = Duration::ZERO;
    while waited < budget {
        let slice = step.min(budget.saturating_sub(waited));
        sleep(slice);
        waited = waited.saturating_add(slice);
        current = probe();
        if !current.any_dangerous() {
            return Ok(());
        }
    }
    Err(current)
}

/// Parse space/comma/`+`-separated modifier names (e.g. `"SUPER+ALT"`, `"mod4"`).
/// Pure.
pub fn parse_modifier_tokens(raw: &str) -> HeldModifiers {
    let mut out = HeldModifiers::default();
    for tok in raw.split(|c: char| !c.is_ascii_alphanumeric() && c != '_') {
        match tok.to_ascii_uppercase().as_str() {
            "SUPER" | "META" | "LOGO" | "WIN" | "MOD4" => out.super_meta = true,
            "ALT" | "MOD1" | "LALT" | "RALT" => out.alt = true,
            "CTRL" | "CONTROL" => out.ctrl = true,
            _ => {}
        }
    }
    out
}

/// Parse Hyprland `j/devices` JSON + optional `submap` reply into [`HeldModifiers`].
/// Supports XKB modifier bitmasks (`Ctrl = 4`, `Alt/Mod1 = 8`, `Super/Mod4 = 64`),
/// string arrays/tokens on keyboard entries, and active non-default Hyprland
/// keybind submaps. Pure.
pub fn parse_hyprland_held_modifiers(devices_json: &str, submap: Option<&str>) -> HeldModifiers {
    let mut out = HeldModifiers::default();
    if let Some(sm) = submap.map(str::trim) {
        if !sm.is_empty() && !sm.eq_ignore_ascii_case("default") && sm != "unknown request" {
            // Inside an active compositor keybind submap, any keystroke can
            // trigger a submap action; treat as SUPER chord hazard.
            out.super_meta = true;
        }
    }

    let Ok(val) = serde_json::from_str::<serde_json::Value>(devices_json) else {
        return out;
    };
    let Some(keyboards) = val.get("keyboards").and_then(|v| v.as_array()) else {
        return out;
    };
    for kb in keyboards {
        for field in ["activeMods", "modifiers", "depressed", "heldModifiers"] {
            match kb.get(field) {
                Some(serde_json::Value::Number(num)) => {
                    if let Some(mask) = num.as_u64() {
                        if (mask & (1 << 2)) != 0 {
                            out.ctrl = true;
                        }
                        if (mask & (1 << 3)) != 0 {
                            out.alt = true;
                        }
                        if (mask & (1 << 6)) != 0 {
                            out.super_meta = true;
                        }
                    }
                }
                Some(serde_json::Value::String(text)) => {
                    out = out.merge(parse_modifier_tokens(text));
                }
                Some(serde_json::Value::Array(items)) => {
                    for item in items {
                        if let Some(text) = item.as_str() {
                            out = out.merge(parse_modifier_tokens(text));
                        }
                    }
                }
                _ => {}
            }
        }
    }
    out
}

/// Best-effort rootless probe of live physical modifiers in the current Linux
/// session (Hyprland IPC `j/devices` + `submap`, plus `$XDG_RUNTIME_DIR/kaydence/held-modifiers`
/// when populated by compositor `hl.is_key_down` bindings).
fn probe_physical_modifiers() -> HeldModifiers {
    let mut held = HeldModifiers::default();
    if super::hyprland::detected() {
        let devices = super::hyprland::request("j/devices").unwrap_or_default();
        let submap = super::hyprland::request("submap");
        held = held.merge(parse_hyprland_held_modifiers(&devices, submap.as_deref()));
    }
    if let Ok(runtime_dir) = std::env::var("XDG_RUNTIME_DIR") {
        if !runtime_dir.is_empty() {
            let state_path = std::path::Path::new(&runtime_dir)
                .join(crate::settings::APP_NAME.to_lowercase())
                .join("held-modifiers");
            if let Ok(contents) = std::fs::read_to_string(state_path) {
                held = held.merge(parse_modifier_tokens(&contents));
            }
        }
    }
    held
}

/// How a guarded delivery ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    /// Every key was sent.
    Complete,
    /// The target lost focus; `sent` keys went out before the check caught it.
    FocusMoved { sent: usize },
}

/// Outcome of a focus- AND K-11 modifier-guarded batch delivery.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuardedDelivery {
    Complete,
    FocusMoved {
        sent: usize,
    },
    ModifiersHeld {
        modifiers: HeldModifiers,
        sent: usize,
    },
}

/// Send `keys` in batches of `every`, asking `still_focused` before each batch;
/// `send` emits one batch and makes it visible to the compositor. Pure over its
/// closures, so the P9 guard is unit-tested without a compositor.
pub fn deliver_guarded<E>(
    keys: &[u32],
    every: usize,
    still_focused: &mut dyn FnMut() -> bool,
    send: &mut dyn FnMut(&[u32]) -> Result<(), E>,
) -> Result<Delivery, E> {
    let mut sent = 0;
    for batch in keys.chunks(every.max(1)) {
        if !still_focused() {
            return Ok(Delivery::FocusMoved { sent });
        }
        send(batch)?;
        sent += batch.len();
    }
    Ok(Delivery::Complete)
}

/// Send `keys` in batches of `every`, checking both `still_focused` (Pitfall P9)
/// and `held_modifiers` (K-11 physical modifier guard) before each batch. Pure.
pub fn deliver_guarded_k11<E>(
    keys: &[u32],
    every: usize,
    still_focused: &mut dyn FnMut() -> bool,
    held_modifiers: &mut dyn FnMut() -> HeldModifiers,
    send: &mut dyn FnMut(&[u32]) -> Result<(), E>,
) -> Result<GuardedDelivery, E> {
    let mut sent = 0;
    for batch in keys.chunks(every.max(1)) {
        if !still_focused() {
            return Ok(GuardedDelivery::FocusMoved { sent });
        }
        let mods = held_modifiers();
        if mods.any_dangerous() {
            return Ok(GuardedDelivery::ModifiersHeld {
                modifiers: mods,
                sent,
            });
        }
        send(batch)?;
        sent += batch.len();
    }
    Ok(GuardedDelivery::Complete)
}

#[derive(Debug, thiserror::Error)]
pub enum VkError {
    #[error("no Wayland display in this session")]
    NoDisplay,
    #[error("the compositor does not offer {0}")]
    Unsupported(&'static str),
    #[error("Wayland protocol error: {0}")]
    Protocol(String),
    #[error("keymap memfd: {0}")]
    Keymap(String),
    #[error(
        "focus moved during delivery: typed {typed} of {total} characters; the rest was withheld"
    )]
    FocusMoved { typed: usize, total: usize },
    #[error(
        "physical modifier ({modifiers}) remained held past 150 ms: typed {typed} of {total} \
         characters; remaining text withheld in history to avoid triggering compositor keybinds"
    )]
    ModifiersHeld {
        modifiers: String,
        typed: usize,
        total: usize,
    },
}

/// Registry/queue state. The virtual keyboard objects emit no events; the seat
/// emits capabilities/name we do not need.
struct VkState;

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for VkState {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

wayland_client::delegate_noop!(VkState: ignore wl_seat::WlSeat);
wayland_client::delegate_noop!(VkState: ignore ZwpVirtualKeyboardManagerV1);
wayland_client::delegate_noop!(VkState: ignore ZwpVirtualKeyboardV1);

/// One live virtual keyboard bound to the default seat.
pub struct VirtualKeyboard {
    conn: Connection,
    queue: EventQueue<VkState>,
    seat: wl_seat::WlSeat,
    manager: ZwpVirtualKeyboardManagerV1,
    keyboard: ZwpVirtualKeyboardV1,
    epoch: Instant,
}

impl VirtualKeyboard {
    /// Connect to the session compositor and create a virtual keyboard. Cheap
    /// (~1 ms): done per injection so a compositor restart never leaves us with
    /// a dead connection.
    pub fn connect() -> Result<Self, VkError> {
        if std::env::var_os("WAYLAND_DISPLAY").is_none() {
            return Err(VkError::NoDisplay);
        }
        let conn = Connection::connect_to_env().map_err(|_| VkError::NoDisplay)?;
        let (globals, mut queue) =
            registry_queue_init::<VkState>(&conn).map_err(|e| VkError::Protocol(e.to_string()))?;
        let qh = queue.handle();
        let seat: wl_seat::WlSeat = globals
            .bind(&qh, 1..=1, ())
            .map_err(|_| VkError::Unsupported("wl_seat"))?;
        let manager: ZwpVirtualKeyboardManagerV1 = globals
            .bind(&qh, 1..=1, ())
            .map_err(|_| VkError::Unsupported("zwp_virtual_keyboard_manager_v1"))?;
        let keyboard = manager.create_virtual_keyboard(&seat, &qh, ());
        // A compositor that forbids virtual keyboards (e.g. Hyprland with
        // `ecosystem:enforce_permissions`) answers with a protocol error here.
        queue
            .roundtrip(&mut VkState)
            .map_err(|e| VkError::Protocol(e.to_string()))?;
        Ok(Self {
            conn,
            queue,
            seat,
            manager,
            keyboard,
            epoch: Instant::now(),
        })
    }

    /// Replace the virtual keyboard with a brand-new device. Hyprland forwards a
    /// virtual keyboard's keymap to the focused client only when that device
    /// becomes the active keyboard, so re-uploading a keymap on the SAME device
    /// leaves the client decoding with the old one (live-found: chunk 2 of a
    /// 300-character passage came out as chunk 1's characters). A fresh device
    /// per keymap forces the switch.
    fn renew_keyboard(&mut self) -> Result<(), VkError> {
        self.keyboard.destroy();
        let qh = self.queue.handle();
        self.keyboard = self.manager.create_virtual_keyboard(&self.seat, &qh, ());
        self.roundtrip()
    }

    /// True when this session can create a virtual keyboard (probe only; the
    /// keyboard is destroyed immediately).
    pub fn available() -> bool {
        Self::connect().is_ok()
    }

    fn now_ms(&self) -> u32 {
        (self.epoch.elapsed().as_millis() & u128::from(u32::MAX)) as u32
    }

    /// Type `text` into whatever surface has keyboard focus. Returns the number
    /// of characters typed; untypable control characters are reported as an
    /// error rather than silently dropped.
    pub fn type_text(&mut self, text: &str) -> Result<usize, VkError> {
        self.type_text_guarded(text, &mut || true)
    }

    /// [`Self::type_text`], re-checking `still_focused` every [`GUARD_EVERY`]
    /// keys and guarding against held physical modifiers (`SUPER`/`ALT`/`CTRL`)
    /// with a bounded `<= 150 ms` pre-delivery release wait (K-11).
    pub fn type_text_guarded(
        &mut self,
        text: &str,
        still_focused: &mut dyn FnMut() -> bool,
    ) -> Result<usize, VkError> {
        self.type_text_guarded_with_modifiers(text, still_focused, &mut probe_physical_modifiers)
    }

    /// Full guarded delivery with an injectable modifier probe for deterministic testing.
    pub fn type_text_guarded_with_modifiers(
        &mut self,
        text: &str,
        still_focused: &mut dyn FnMut() -> bool,
        held_modifiers: &mut dyn FnMut() -> HeldModifiers,
    ) -> Result<usize, VkError> {
        let plan = plan_typing(text, MAX_KEYS_PER_KEYMAP);
        if plan.skipped > 0 {
            return Err(VkError::Keymap(format!(
                "{} control character(s) cannot be typed",
                plan.skipped
            )));
        }
        let total_keys = plan.key_count();
        if let Err(held) = wait_for_modifier_release(
            MODIFIER_RELEASE_WAIT_BUDGET,
            MODIFIER_POLL_INTERVAL,
            held_modifiers,
            &mut std::thread::sleep,
        ) {
            return Err(VkError::ModifiersHeld {
                modifiers: held.to_string(),
                typed: 0,
                total: total_keys,
            });
        }

        let mut typed = 0;
        for (n, chunk) in plan.chunks.iter().enumerate() {
            if n > 0 {
                self.renew_keyboard()?;
            }
            self.upload_keymap(&chunk.keymap)?;
            self.keyboard.modifiers(0, 0, 0, 0);
            self.roundtrip()?;
            std::thread::sleep(KEYMAP_SETTLE);
            let (keyboard, queue, epoch) = (&self.keyboard, &mut self.queue, self.epoch);
            let outcome = deliver_guarded_k11(
                &chunk.keys,
                GUARD_EVERY,
                still_focused,
                held_modifiers,
                &mut |batch| {
                    for key in batch {
                        let t = (epoch.elapsed().as_millis() & u128::from(u32::MAX)) as u32;
                        keyboard.key(t, *key, KEY_PRESSED);
                        keyboard.key(t, *key, KEY_RELEASED);
                    }
                    queue
                        .roundtrip(&mut VkState)
                        .map(|_| ())
                        .map_err(|e| VkError::Protocol(e.to_string()))
                },
            )?;
            match outcome {
                GuardedDelivery::Complete => typed += chunk.keys.len(),
                GuardedDelivery::FocusMoved { sent } => {
                    let _ = self.roundtrip();
                    return Err(VkError::FocusMoved {
                        typed: typed + sent,
                        total: total_keys,
                    });
                }
                GuardedDelivery::ModifiersHeld { modifiers, sent } => {
                    let _ = self.roundtrip();
                    return Err(VkError::ModifiersHeld {
                        modifiers: modifiers.to_string(),
                        typed: typed + sent,
                        total: total_keys,
                    });
                }
            }
            // Every key of this chunk must be delivered under THIS keymap before
            // the next chunk replaces it.
            self.roundtrip()?;
        }
        Ok(typed)
    }

    fn upload_keymap(&mut self, keymap: &str) -> Result<(), VkError> {
        let fd = rustix::fs::memfd_create(
            "keymap",
            rustix::fs::MemfdFlags::CLOEXEC | rustix::fs::MemfdFlags::ALLOW_SEALING,
        )
        .map_err(|e| VkError::Keymap(e.to_string()))?;
        let mut file = std::fs::File::from(fd);
        // The protocol wants a NUL-terminated XKB string.
        file.write_all(keymap.as_bytes())
            .and_then(|_| file.write_all(&[0]))
            .map_err(|e| VkError::Keymap(e.to_string()))?;
        // Seal so the compositor can mmap it without fearing a later resize.
        let _ = rustix::fs::fcntl_add_seals(
            &file,
            rustix::fs::SealFlags::SHRINK
                | rustix::fs::SealFlags::GROW
                | rustix::fs::SealFlags::WRITE,
        );
        let size = u32::try_from(keymap.len() + 1)
            .map_err(|_| VkError::Keymap("keymap too large".into()))?;
        self.keyboard
            .keymap(KEYMAP_FORMAT_XKB_V1, file.as_fd(), size);
        // The request (with its fd) is queued; flush before `file` drops.
        self.conn
            .flush()
            .map_err(|e| VkError::Protocol(e.to_string()))
    }

    fn roundtrip(&mut self) -> Result<(), VkError> {
        self.queue
            .roundtrip(&mut VkState)
            .map(|_| ())
            .map_err(|e| VkError::Protocol(e.to_string()))
    }
}

impl Drop for VirtualKeyboard {
    fn drop(&mut self) {
        self.keyboard.destroy();
        let _ = self.conn.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(
        keys: &[u32],
        mut focus: impl FnMut(usize) -> bool,
    ) -> (Result<Delivery, &'static str>, Vec<Vec<u32>>) {
        let mut batches: Vec<Vec<u32>> = Vec::new();
        let mut checks = 0;
        let result = deliver_guarded(
            keys,
            GUARD_EVERY,
            &mut || {
                checks += 1;
                focus(checks)
            },
            &mut |batch| {
                batches.push(batch.to_vec());
                Ok(())
            },
        );
        (result, batches)
    }

    #[test]
    fn steady_focus_sends_every_key_in_small_batches() {
        let keys: Vec<u32> = (1..=10).collect();
        let (result, batches) = run(&keys, |_| true);
        assert_eq!(result, Ok(Delivery::Complete));
        assert_eq!(
            batches,
            vec![vec![1, 2, 3, 4], vec![5, 6, 7, 8], vec![9, 10]]
        );
    }

    #[test]
    fn focus_change_mid_delivery_withholds_the_rest() {
        // Focus holds for the first two checks, then the user switches window.
        let keys: Vec<u32> = (1..=20).collect();
        let (result, batches) = run(&keys, |check| check <= 2);
        assert_eq!(result, Ok(Delivery::FocusMoved { sent: 8 }));
        assert_eq!(batches.concat(), (1..=8).collect::<Vec<u32>>());
    }

    #[test]
    fn focus_lost_before_the_first_key_sends_nothing() {
        let (result, batches) = run(&[1, 2, 3], |_| false);
        assert_eq!(result, Ok(Delivery::FocusMoved { sent: 0 }));
        assert!(batches.is_empty());
    }

    #[test]
    fn send_errors_propagate() {
        let result = deliver_guarded(&[1, 2, 3, 4, 5], 2, &mut || true, &mut |_| Err("boom"));
        assert_eq!(result, Err("boom"));
    }

    #[test]
    fn at_most_one_batch_can_leak_after_a_switch() {
        // Whatever the timing, keys sent after the last passing check are
        // bounded by the batch size.
        for switch_after in 0..6 {
            let keys: Vec<u32> = (1..=24).collect();
            let (result, _) = run(&keys, |check| check <= switch_after);
            let Ok(Delivery::FocusMoved { sent }) = result else {
                panic!("expected an interrupted delivery");
            };
            assert_eq!(sent, switch_after * GUARD_EVERY);
        }
    }

    // ── K-11 physical modifier guard tests ──

    #[test]
    fn k11_modifier_wait_returns_immediately_when_clear() {
        let mut sleeps = Vec::new();
        let res = wait_for_modifier_release(
            MODIFIER_RELEASE_WAIT_BUDGET,
            MODIFIER_POLL_INTERVAL,
            &mut HeldModifiers::default,
            &mut |d| sleeps.push(d),
        );
        assert_eq!(res, Ok(()));
        assert!(sleeps.is_empty());
    }

    #[test]
    fn k11_modifier_wait_succeeds_if_super_alt_releases_within_150ms() {
        let mut polls = 0usize;
        let mut slept = Duration::ZERO;
        let res = wait_for_modifier_release(
            MODIFIER_RELEASE_WAIT_BUDGET,
            MODIFIER_POLL_INTERVAL,
            &mut || {
                polls += 1;
                if polls <= 3 {
                    HeldModifiers {
                        super_meta: true,
                        alt: true,
                        ctrl: false,
                    }
                } else {
                    HeldModifiers::default()
                }
            },
            &mut |d| slept += d,
        );
        assert_eq!(res, Ok(()));
        assert_eq!(slept, Duration::from_millis(45));
    }

    #[test]
    fn k11_modifier_wait_times_out_at_150ms_without_dropping_words() {
        let mut slept = Duration::ZERO;
        let held = HeldModifiers {
            super_meta: true,
            alt: true,
            ctrl: false,
        };
        let res = wait_for_modifier_release(
            MODIFIER_RELEASE_WAIT_BUDGET,
            MODIFIER_POLL_INTERVAL,
            &mut || held,
            &mut |d| slept += d,
        );
        assert_eq!(res, Err(held));
        assert_eq!(slept, MODIFIER_RELEASE_WAIT_BUDGET);
        assert_eq!(held.to_string(), "SUPER+ALT");
    }

    #[test]
    fn k11_mid_delivery_modifier_press_stops_before_next_batch() {
        let keys: Vec<u32> = (1..=12).collect();
        let mut batches: Vec<Vec<u32>> = Vec::new();
        let mut batch_idx = 0usize;
        let outcome = deliver_guarded_k11(
            &keys,
            GUARD_EVERY,
            &mut || true,
            &mut || {
                batch_idx += 1;
                if batch_idx >= 2 {
                    HeldModifiers {
                        super_meta: false,
                        alt: false,
                        ctrl: true,
                    }
                } else {
                    HeldModifiers::default()
                }
            },
            &mut |batch| {
                batches.push(batch.to_vec());
                Ok::<(), &'static str>(())
            },
        )
        .unwrap();

        assert_eq!(
            outcome,
            GuardedDelivery::ModifiersHeld {
                modifiers: HeldModifiers {
                    super_meta: false,
                    alt: false,
                    ctrl: true
                },
                sent: 4
            }
        );
        assert_eq!(batches, vec![vec![1, 2, 3, 4]]);
    }

    #[test]
    fn k11_hyprland_devices_and_submap_parser_detects_held_modifiers() {
        let clear = r#"{"keyboards":[{"name":"at-translated-set-2-keyboard","activeMods":0}]}"#;
        assert_eq!(
            parse_hyprland_held_modifiers(clear, Some("default\n")),
            HeldModifiers::default()
        );

        let super_alt_mask = r#"{"keyboards":[{"name":"usb-kb","activeMods":72}]}"#; // 64 (Mod4) + 8 (Alt)
        assert_eq!(
            parse_hyprland_held_modifiers(super_alt_mask, Some("default")),
            HeldModifiers {
                super_meta: true,
                alt: true,
                ctrl: false
            }
        );

        let string_mods = r#"{"keyboards":[{"name":"usb-kb","modifiers":["CTRL"]}]}"#;
        assert_eq!(
            parse_hyprland_held_modifiers(string_mods, None),
            HeldModifiers {
                super_meta: false,
                alt: false,
                ctrl: true
            }
        );

        // Active non-default submap flags super_meta chord hazard even if devices JSON is empty.
        assert_eq!(
            parse_hyprland_held_modifiers("{}", Some("resize")),
            HeldModifiers {
                super_meta: true,
                alt: false,
                ctrl: false
            }
        );
    }
}
