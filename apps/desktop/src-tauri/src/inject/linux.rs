//! Linux text-injection backend (P1-P0-3, ADR-0013, ADR-0023).
//!
//! ADR-0013 ladder, as it runs in the shipped app:
//!   1. **Detect** with AT-SPI2: a background focus tracker classifies the focused
//!      accessible (secure-field signal, non-negotiable #8). AT-SPI `InsertText`
//!      is not used for delivery — it no-ops on modern GNOME (ADR-0013 amendment).
//!   2. **Type** through the best keystroke channel this session offers:
//!      `zwp_virtual_keyboard_v1` (Hyprland/Omarchy, Sway, wlroots — rootless,
//!      full Unicode; `wayland_vk.rs`), else `/dev/uinput` when the user has
//!      opted into device access (GNOME/KDE; ASCII-only today; `uinput.rs`).
//!   3. **Clipboard** fallback is not offered on Linux yet (caps say so honestly).
//!
//! Focus truth: on Hyprland the compositor tells us the focused window and its
//! pid (`hyprland.rs`). An AT-SPI observation only counts when it comes from
//! that same process — a stale "Editable" from an app the user already left can
//! never vouch for the window that will actually receive the keys. Without
//! compositor focus (GNOME/KDE Wayland) only a *Secure* observation is honoured
//! (fail-safe); everything else is `Unknown` and follows the disclosed
//! Lenient/Strict policy.
#![cfg(target_os = "linux")]
#![allow(dead_code)]

use super::{
    decide_secure, wayland_vk::VkError, FieldKind, InjectError, InjectorCaps, KeystrokeChannel,
    PolicyDecision, TextInjector, UnknownFieldPolicy,
};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Map an AT-SPI role + editable state to our platform-agnostic [`FieldKind`].
/// A password role is secure regardless of the editable bit; a non-editable
/// object is not an injection target. Pure + total.
pub fn role_to_field_kind(role: atspi::Role, editable: bool) -> FieldKind {
    match role {
        atspi::Role::PasswordText => FieldKind::Secure,
        _ if editable => FieldKind::Editable,
        _ => FieldKind::NoTarget,
    }
}

// ─────────────────────────────── focus classification ──────────────────────

/// The latest AT-SPI focus observation: what kind of field, in which process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FocusObservation {
    pub kind: FieldKind,
    pub pid: Option<u32>,
}

/// What the compositor reports about keyboard focus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompositorFocus {
    /// No compositor focus API (GNOME/KDE Wayland, or IPC unavailable).
    Unavailable,
    /// Compositor says no window holds focus (empty workspace, layer surface).
    NoWindow,
    /// A window holds focus; `pid` when the compositor knows it.
    Window { pid: Option<u32> },
}

/// Combine the AT-SPI observation with compositor focus into the field kind the
/// secure-field policy decides on. Pure and total — the whole trust model:
/// - any `Secure` AT-SPI observation ALWAYS wins, even when the compositor
///   reports `NoWindow` (e.g. `hyprpolkitagent` / `pinentry` layer-shell modals)
///   or a different PID (out-of-process credential helpers);
/// - compositor + a11y agree on the process → trust the a11y classification;
/// - they disagree / a11y silent → `Unknown` (opaque client).
pub fn classify_focus(obs: Option<FocusObservation>, compositor: CompositorFocus) -> FieldKind {
    if matches!(obs, Some(o) if o.kind == FieldKind::Secure) {
        return FieldKind::Secure;
    }
    match compositor {
        CompositorFocus::Window {
            pid: Some(window_pid),
        } => match obs {
            Some(o) if o.pid == Some(window_pid) => o.kind,
            _ => FieldKind::Unknown,
        },
        CompositorFocus::Window { pid: None }
        | CompositorFocus::NoWindow
        | CompositorFocus::Unavailable => FieldKind::Unknown,
    }
}

/// Pure classifier for credential/password-prompt process `comm` names inside a
/// focused terminal or desktop session (defense in depth when a CLI prompt does
/// not expose AT-SPI `PasswordText`).
pub fn is_credential_prompt_comm(comm: &str) -> bool {
    let trimmed = comm.trim();
    matches!(
        trimmed,
        "sudo"
            | "su"
            | "passwd"
            | "doas"
            | "pkexec"
            | "pinentry"
            | "pinentry-curses"
            | "pinentry-tty"
            | "pinentry-gtk-2"
            | "pinentry-gnome3"
            | "pinentry-qt"
            | "hyprpolkitagent"
            | "polkit-agent-he"
            | "ssh-askpass"
            | "systemd-ask-pas"
            | "cryptsetup"
    )
}

fn has_credential_prompt_process(root_pid: u32) -> bool {
    let mut frontier = vec![root_pid];
    for depth in 0..3 {
        let mut next = Vec::new();
        for pid in frontier {
            if let Ok(comm) = std::fs::read_to_string(format!("/proc/{pid}/comm")) {
                if is_credential_prompt_comm(&comm) {
                    return true;
                }
            }
            if depth == 2 {
                continue;
            }
            let Ok(tasks) = std::fs::read_dir(format!("/proc/{pid}/task")) else {
                continue;
            };
            for task in tasks.flatten().take(16) {
                let children_path = task.path().join("children");
                if let Ok(children) = std::fs::read_to_string(children_path) {
                    for token in children.split_whitespace().take(32) {
                        if let Ok(child_pid) = token.parse::<u32>() {
                            next.push(child_pid);
                        }
                    }
                }
            }
        }
        if next.is_empty() {
            break;
        }
        frontier = next;
    }
    false
}

pub fn copy_text_to_clipboard(text: &str, _concealed: bool) -> Result<(), InjectError> {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let candidates: &[(&str, &[&str])] = &[
        ("wl-copy", &[]),
        ("xclip", &["-selection", "clipboard"]),
        ("xsel", &["--clipboard", "--input"]),
    ];
    for (bin, args) in candidates {
        if let Ok(mut child) = Command::new(bin)
            .args(*args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            if let Some(mut stdin) = child.stdin.take() {
                if stdin.write_all(text.as_bytes()).is_ok() {
                    drop(stdin);
                    if child.wait().is_ok_and(|status| status.success()) {
                        return Ok(());
                    }
                }
            }
        }
    }
    Err(InjectError::Message(
        "Linux clipboard helper unavailable (install wl-clipboard or xclip)".to_string(),
    ))
}

// ─────────────────────────────── AT-SPI focus tracker ──────────────────────

/// The tracker's shared state: the latest focus observation, plus its AT-SPI
/// bus connection so delivery can run an on-demand lookup (see
/// [`lookup_focused`]).
struct FocusTracker {
    latest: Mutex<Option<TrackedFocus>>,
    conn: OnceLock<zbus::Connection>,
}

type FocusCell = Arc<FocusTracker>;

/// Bounds for the on-demand focused-element lookup. Delivery happens after
/// ASR, so a few tens of ms are affordable; a runaway tree (a browser) or a
/// hung app degrades to "no observation" → `Unknown`, never a stall.
const LOOKUP_MAX_NODES: usize = 3000;
const LOOKUP_BUDGET: Duration = Duration::from_millis(150);

/// Max cached bus-name → pid lookups before the cache is reset.
const PID_CACHE_LIMIT: usize = 512;

#[derive(Debug, Clone)]
struct TrackedFocus {
    bus_name: String,
    path: String,
    obs: FocusObservation,
}

/// One tracker per process: a background thread on the AT-SPI bus. Started only
/// inside a graphical session; if the bus is unavailable the thread exits and
/// every lookup is simply "no observation" (→ `Unknown`).
fn focus_tracker() -> Option<&'static FocusCell> {
    static TRACKER: OnceLock<Option<FocusCell>> = OnceLock::new();
    TRACKER
        .get_or_init(|| {
            let graphical = std::env::var_os("WAYLAND_DISPLAY").is_some()
                || std::env::var_os("DISPLAY").is_some();
            if !graphical {
                return None;
            }
            let cell: FocusCell = Arc::new(FocusTracker {
                latest: Mutex::new(None),
                conn: OnceLock::new(),
            });
            let publish = Arc::clone(&cell);
            std::thread::Builder::new()
                .name("atspi-focus".into())
                .spawn(move || {
                    if let Err(err) = pollster::block_on(track_focus(publish)) {
                        eprintln!("AT-SPI focus tracking unavailable: {err}");
                    }
                })
                .ok()?;
            Some(cell)
        })
        .as_ref()
}

async fn track_focus(publish: FocusCell) -> Result<(), Box<dyn std::error::Error>> {
    use atspi::connection::AccessibilityConnection;
    use atspi::events::object::StateChangedEvent;
    use atspi::proxy::accessible::AccessibleProxy;
    use atspi::State;
    use futures_lite::stream::StreamExt;
    use std::collections::HashMap;

    let conn = AccessibilityConnection::new().await?;
    conn.register_event::<StateChangedEvent>().await?;
    let _ = publish.conn.set(conn.connection().clone());
    let dbus = zbus::fdo::DBusProxy::new(conn.connection()).await?;
    let mut pids: HashMap<String, Option<u32>> = HashMap::new();
    let events = conn.event_stream();
    futures_lite::pin!(events);

    while let Some(ev) = events.next().await {
        let Ok(atspi::Event::Object(atspi::events::ObjectEvents::StateChanged(sc))) = ev else {
            continue;
        };
        if sc.state != State::Focused {
            continue;
        }
        let Some(name) = sc.item.name() else { continue };
        let bus_name = name.as_str().to_string();
        let path = sc.item.path().as_str().to_string();

        if !sc.enabled {
            // The tracked widget lost focus without a successor announcing
            // itself: forget it rather than let it vouch for the next field.
            if let Ok(mut slot) = publish.latest.lock() {
                if slot
                    .as_ref()
                    .is_some_and(|t| t.bus_name == bus_name && t.path == path)
                {
                    *slot = None;
                }
            }
            continue;
        }

        // A single app vanishing mid-event must never end tracking for the
        // whole session: every per-event failure just skips that event.
        let Ok(builder) = AccessibleProxy::builder(conn.connection())
            .destination(name.to_owned())
            .and_then(|b| b.path(sc.item.path().to_owned()))
        else {
            continue;
        };
        let Ok(acc) = builder.build().await else {
            continue;
        };
        let Ok(role) = acc.get_role().await else {
            continue;
        };
        let editable = matches!(acc.get_state().await, Ok(s) if s.contains(State::Editable));
        let pid = match pids.get(&bus_name) {
            Some(pid) => *pid,
            None => {
                let pid = dbus
                    .get_connection_unix_process_id(zbus::names::BusName::Unique(name.to_owned()))
                    .await
                    .ok();
                // Unique bus names are never reused, so entries only go stale;
                // bound the cache for very long sessions.
                if pids.len() >= PID_CACHE_LIMIT {
                    pids.clear();
                }
                pids.insert(bus_name.clone(), pid);
                pid
            }
        };
        let obs = FocusObservation {
            kind: role_to_field_kind(role, editable),
            pid,
        };
        if let Ok(mut slot) = publish.latest.lock() {
            *slot = Some(TrackedFocus {
                bus_name,
                path,
                obs,
            });
        }
    }
    Ok(())
}

// ─────────────────────────── on-demand focus lookup ────────────────────────
//
// Events alone miss a field that already had focus before the tracker
// connected (Kaydence launched while a password prompt was up) or whose focus
// event was dropped. Live-found 2026-09-26: that case classified a GTK4
// password entry as Unknown and Lenient typed into it. So when no event
// observation vouches for the compositor-focused process, delivery searches
// that process's accessibility tree for the element holding focus.

/// The process to search actively, if the event-driven observation cannot
/// vouch for the compositor-focused window. Pure.
pub fn lookup_pid(obs: Option<FocusObservation>, compositor: CompositorFocus) -> Option<u32> {
    match compositor {
        CompositorFocus::Window {
            pid: Some(window_pid),
        } if obs.and_then(|o| o.pid) != Some(window_pid) => Some(window_pid),
        _ => None,
    }
}

/// Find the focused accessible in `pid`'s tree, within [`LOOKUP_BUDGET`].
/// Runs on a helper thread so a hung application can never stall delivery;
/// any failure or timeout is "no observation".
fn lookup_focused(tracker: &FocusTracker, pid: u32) -> Option<FocusObservation> {
    let conn = tracker.conn.get()?.clone();
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("atspi-lookup".into())
        .spawn(move || {
            let deadline = Instant::now() + LOOKUP_BUDGET;
            let _ = tx.send(pollster::block_on(find_focused(&conn, pid, deadline)));
        })
        .ok()?;
    rx.recv_timeout(LOOKUP_BUDGET + Duration::from_millis(50))
        .ok()
        .flatten()
}

async fn find_focused(
    conn: &zbus::Connection,
    pid: u32,
    deadline: Instant,
) -> Option<FocusObservation> {
    use atspi::proxy::accessible::{AccessibleProxy, ObjectRefExt};
    use atspi::State;
    use std::collections::VecDeque;

    let registry = AccessibleProxy::builder(conn)
        .destination("org.a11y.atspi.Registry")
        .ok()?
        .path("/org/a11y/atspi/accessible/root")
        .ok()?
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await
        .ok()?;
    let dbus = zbus::fdo::DBusProxy::new(conn).await.ok()?;
    for app in registry.get_children().await.ok()? {
        if Instant::now() > deadline {
            return None;
        }
        let Some(name) = app.name() else { continue };
        let owner = zbus::names::BusName::Unique(name.clone());
        if dbus.get_connection_unix_process_id(owner).await.ok() != Some(pid) {
            continue;
        }
        let mut queue = VecDeque::from([(app, 0usize)]);
        let mut visited = 0usize;
        while let Some((node, depth)) = queue.pop_front() {
            if visited >= LOOKUP_MAX_NODES || Instant::now() > deadline {
                return None;
            }
            visited += 1;
            let Ok(acc) = node.as_accessible_proxy(conn).await else {
                continue;
            };
            let Ok(states) = acc.get_state().await else {
                continue;
            };
            if depth > 0 && states.contains(State::Focused) {
                let role = acc.get_role().await.ok()?;
                return Some(FocusObservation {
                    kind: role_to_field_kind(role, states.contains(State::Editable)),
                    pid: Some(pid),
                });
            }
            // Keyboard focus lives in a visible subtree; skip hidden branches.
            if depth > 0 && !states.contains(State::Showing) {
                continue;
            }
            if let Ok(children) = acc.get_children().await {
                queue.extend(children.into_iter().map(|child| (child, depth + 1)));
            }
        }
    }
    None
}

// ─────────────────────────────── the injector ──────────────────────────────

/// The shipped Linux injector. Channel detection runs once at construction.
pub struct LinuxTextInjector {
    keystroke: KeystrokeChannel,
    tracker: Option<&'static FocusCell>,
    destination: Option<WindowPin>,
    unverified: std::cell::Cell<bool>,
}

impl LinuxTextInjector {
    /// Detect this session's best keystroke channel and start focus tracking.
    pub fn detect() -> Self {
        let keystroke = if super::wayland_vk::VirtualKeyboard::available() {
            KeystrokeChannel::WaylandVirtualKeyboard
        } else if uinput_writable() {
            KeystrokeChannel::LinuxUinput
        } else {
            KeystrokeChannel::None
        };
        Self {
            keystroke,
            tracker: focus_tracker(),
            destination: None,
            unverified: std::cell::Cell::new(false),
        }
    }

    fn tracked(&self) -> Option<FocusObservation> {
        self.tracker?.latest.lock().ok()?.as_ref().map(|t| t.obs)
    }

    fn lookup(&self, pid: u32) -> Option<FocusObservation> {
        lookup_focused(self.tracker?, pid)
    }
}

/// Pin the original window before connecting a keyboard. A lost Hyprland
/// target cannot fall back to a compositor without a focus API.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct WindowPin {
    address: Option<String>,
    focus: CompositorFocus,
}

impl WindowPin {
    pub(super) fn capture() -> Option<Self> {
        let pin = Self::current();
        if pin
            .address
            .as_deref()
            .is_some_and(|addr| !addr.is_empty() && addr != "0x0")
            && matches!(pin.focus, CompositorFocus::Window {pid: Some(pid)} if pid > 0)
        {
            Some(pin)
        } else {
            None
        }
    }

    pub(super) fn matches_current(&self) -> bool {
        Self::capture().as_ref() == Some(self)
    }

    fn current() -> Self {
        if !super::hyprland::detected() {
            return Self {
                address: None,
                focus: CompositorFocus::Unavailable,
            };
        }
        Self::from_hyprland(super::hyprland::active_window())
    }

    fn from_hyprland(active: Option<super::hyprland::ActiveWindow>) -> Self {
        match active {
            Some(w) => Self {
                address: Some(w.address),
                focus: CompositorFocus::Window { pid: w.pid },
            },
            None => Self {
                address: None,
                focus: CompositorFocus::NoWindow,
            },
        }
    }

    fn bound(
        target: Option<&crate::events::AppRef>,
        active: Option<super::hyprland::ActiveWindow>,
    ) -> Self {
        Self::from_hyprland(active.filter(|window| {
            target.is_some_and(|app| {
                !app.id.trim().is_empty()
                    && app.id != crate::profiles::UNKNOWN_APP_ID
                    && app.id == window.class
            })
        }))
    }
}

/// First call runs after device setup and keymap settling. Only that call
/// may search the accessibility tree. The result remains valid for this
/// delivery while neither the tracked observation nor the window changes.
fn batch_guard(
    target: WindowPin,
    policy: UnknownFieldPolicy,
    mut current: impl FnMut() -> WindowPin,
    mut tracked: impl FnMut() -> Option<FocusObservation>,
    mut lookup: impl FnMut(u32) -> Option<FocusObservation>,
    mut credential_prompt: impl FnMut(u32) -> bool,
    mut note_unverified: impl FnMut(),
) -> impl FnMut() -> Result<(), InjectError> {
    let mut first = true;
    let mut fallback = None;
    move || {
        let before = tracked();
        if before.is_some_and(|obs| obs.kind == FieldKind::Secure) {
            return Err(InjectError::SecureField);
        }
        if first {
            first = false;
            if let Some(found) = lookup_pid(before, target.focus).and_then(&mut lookup) {
                if found.kind == FieldKind::Secure {
                    return Err(InjectError::SecureField);
                }
                fallback = Some((before, found));
            }
        }
        let mut prompt = |focus| matches!(focus, CompositorFocus::Window { pid: Some(pid) } if credential_prompt(pid));
        if prompt(target.focus) {
            return Err(InjectError::SecureField);
        }
        // Check the actual address *after* the tree and process probes.
        let window = current();
        if window.focus != target.focus && prompt(window.focus) {
            return Err(InjectError::SecureField);
        }
        let latest = tracked();
        let observation = match fallback {
            Some((original, found)) if before == original && latest == original => Some(found),
            _ => {
                fallback = None;
                latest
            }
        };
        match decide_secure(classify_focus(observation, window.focus), policy) {
            PolicyDecision::Refuse(crate::events::HoldReason::SecureField) => {
                Err(InjectError::SecureField)
            }
            PolicyDecision::Inject { verified }
                if window == target && window.focus != CompositorFocus::NoWindow =>
            {
                if !verified {
                    note_unverified();
                }
                Ok(())
            }
            _ => Err(InjectError::Unavailable),
        }
    }
}

/// The Wayland guard is boolean. Keep its typed refusal and combine it with
/// the number of keys the compositor already received across all keymaps.
fn guarded_wayland(
    mut check: impl FnMut() -> Result<(), InjectError>,
    send: impl FnOnce(&mut dyn FnMut() -> bool) -> Result<usize, VkError>,
) -> Result<(), InjectError> {
    let mut refusal = None;
    let mut approved = false;
    let result = send(&mut || {
        refusal = check().err();
        approved |= refusal.is_none();
        refusal.is_none()
    });
    match result {
        Ok(_) => Ok(()),
        Err(VkError::FocusMoved { typed: 0, .. }) => {
            Err(refusal.unwrap_or(InjectError::Unavailable))
        }
        Err(VkError::FocusMoved { .. }) if refusal == Some(InjectError::SecureField) => {
            Err(InjectError::PartialSecureField)
        }
        Err(VkError::ModifiersHeld { typed: 0, .. }) => Err(InjectError::Unavailable),
        Err(_) if !approved => Err(InjectError::Unavailable),
        Err(error) => Err(InjectError::Message(error.to_string())),
    }
}

fn guarded_uinput<K>(
    text: &str,
    mut check: impl FnMut() -> Result<(), InjectError>,
    open: impl FnOnce() -> std::io::Result<K>,
    mut send: impl FnMut(&mut K, &str) -> std::io::Result<usize>,
) -> Result<(), InjectError> {
    // Preflight the entire utterance. The uinput keymap is ASCII only.
    if !text.is_ascii() || super::uinput::typable_count(text) != text.len() {
        return Err(InjectError::Unavailable);
    }
    let mut kb = open().map_err(|_| InjectError::Unavailable)?;
    let every = super::wayland_vk::GUARD_EVERY;
    for typed in (0..text.len()).step_by(every) {
        // The preflight guarantees that byte offsets are character boundaries.
        let batch = &text[typed..text.len().min(typed + every)];
        if let Err(err) = check() {
            return Err(if typed == 0 {
                err
            } else {
                err.after_partial_send()
            });
        }
        let count =
            send(&mut kb, batch).map_err(|err| InjectError::Message(format!("uinput: {err}")))?;
        if count != batch.len() {
            return Err(if typed == 0 && count == 0 {
                InjectError::Unavailable
            } else {
                InjectError::Message("uinput delivery interrupted".into())
            });
        }
    }
    Ok(())
}

/// uinput is opt-in: it counts only when the user has already granted device
/// access (udev rule / `input` group — see scripts/linux-inject-demo.sh). We
/// never escalate to get it.
fn uinput_writable() -> bool {
    rustix::fs::access("/dev/uinput", rustix::fs::Access::WRITE_OK).is_ok()
}

impl TextInjector for LinuxTextInjector {
    fn take_unverified_focus(&self) -> bool {
        self.unverified.replace(false)
    }

    fn capture_window(&self) -> super::WindowBinding {
        super::WindowBinding::capture()
    }

    fn bind_destination(
        &mut self,
        target: Option<&crate::events::AppRef>,
        window: &super::WindowBinding,
    ) {
        // Production delivery binds before the first blocking field lookup.
        // An explicitly unverified target must never become an unbound send.
        let current = WindowPin::bound(target, super::hyprland::active_window());
        self.destination = Some(match &window.native {
            Some(original) if *original == current => original.clone(),
            _ => WindowPin::from_hyprland(None),
        });
    }

    fn caps(&self) -> InjectorCaps {
        InjectorCaps {
            native_text_insert: false,
            keystroke: self.keystroke,
            clipboard: false,
        }
    }

    fn focused_field(&self) -> FieldKind {
        let compositor = WindowPin::current().focus;
        if let CompositorFocus::Window {
            pid: Some(window_pid),
        } = compositor
        {
            if has_credential_prompt_process(window_pid) {
                return FieldKind::Secure;
            }
        }
        let observed = self.tracked();
        if observed.is_some_and(|obs| obs.kind == FieldKind::Secure) {
            return FieldKind::Secure;
        }
        // No event vouches for the focused window: ask its accessibility tree
        // directly (#8 — a password field focused before launch).
        let Some(pid) = lookup_pid(observed, compositor) else {
            return classify_focus(observed, compositor);
        };
        let found = self.lookup(pid);
        // An event arriving during the lookup supersedes a stale result.
        // A secure result from either source remains terminal.
        let latest = self.tracked();
        if found.is_some_and(|obs| obs.kind == FieldKind::Secure) {
            return FieldKind::Secure;
        }
        classify_focus(if latest == observed { found } else { latest }, compositor)
    }

    fn insert_native(&mut self, _text: &str) -> Result<(), InjectError> {
        Err(InjectError::Unavailable)
    }

    fn synth_text(&mut self, text: &str) -> Result<(), InjectError> {
        self.synth_checked(text, UnknownFieldPolicy::Strict)
    }

    fn synth_checked(&mut self, text: &str, policy: UnknownFieldPolicy) -> Result<(), InjectError> {
        if text.is_empty() {
            return Err(InjectError::Unavailable);
        }
        // Direct injector self-tests have no application-level binding.
        let target = self.destination.take().unwrap_or_else(WindowPin::current);
        let check = batch_guard(
            target,
            policy,
            WindowPin::current,
            || self.tracked(),
            |pid| self.lookup(pid),
            has_credential_prompt_process,
            || self.unverified.set(true),
        );
        match self.keystroke {
            KeystrokeChannel::WaylandVirtualKeyboard => {
                let mut kb = super::wayland_vk::VirtualKeyboard::connect()
                    .map_err(|_| InjectError::Unavailable)?;
                guarded_wayland(check, |guard| kb.type_text_guarded(text, guard))
            }
            KeystrokeChannel::LinuxUinput => guarded_uinput(
                text,
                check,
                super::uinput::UinputKeyboard::open,
                super::uinput::UinputKeyboard::type_text,
            ),
            _ => Err(InjectError::Unavailable),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn password_role_is_secure_even_if_editable() {
        assert_eq!(
            role_to_field_kind(atspi::Role::PasswordText, true),
            FieldKind::Secure
        );
    }

    #[test]
    fn editable_entry_is_a_target() {
        assert_eq!(
            role_to_field_kind(atspi::Role::Entry, true),
            FieldKind::Editable
        );
    }

    #[test]
    fn non_editable_is_no_target() {
        assert_eq!(
            role_to_field_kind(atspi::Role::Label, false),
            FieldKind::NoTarget
        );
    }

    fn obs(kind: FieldKind, pid: u32) -> Option<FocusObservation> {
        Some(FocusObservation {
            kind,
            pid: Some(pid),
        })
    }

    fn window(address: &str) -> WindowPin {
        WindowPin {
            address: Some(address.into()),
            focus: CompositorFocus::Window { pid: Some(42) },
        }
    }

    #[test]
    fn binding_rejects_another_application_before_the_field_lookup() {
        let active = super::super::hyprland::parse_active_window(
            r#"{"address":"A","class":"editor","pid":42}"#,
        );
        let mut target = active.as_ref().unwrap().app_ref().unwrap();
        assert_eq!(WindowPin::bound(Some(&target), active.clone()), window("A"));
        target.id = "mail".into();
        assert_eq!(
            WindowPin::bound(Some(&target), active).focus,
            CompositorFocus::NoWindow
        );
    }

    #[test]
    fn missing_compositor_identity_cannot_reopen_a_bound_delivery() {
        // No compositor API is distinct from an empty Hyprland workspace.
        // Neither can replace a verified app, even for a lenient field policy.
        let mut check = batch_guard(
            WindowPin::bound(None, None),
            UnknownFieldPolicy::Lenient,
            || WindowPin {
                address: None,
                focus: CompositorFocus::Unavailable,
            },
            || obs(FieldKind::Editable, 42),
            |_| None,
            |_| false,
            || {},
        );
        assert_eq!(check(), Err(InjectError::Unavailable));
    }

    #[test]
    fn both_channels_stop_on_same_window_password_after_setup_or_first_batch() {
        use std::cell::Cell;
        for wayland in [true, false] {
            for during_setup in [true, false] {
                let field = Cell::new(FieldKind::Editable);
                let check = batch_guard(
                    window("A"),
                    UnknownFieldPolicy::Lenient,
                    || window("A"),
                    || obs(field.get(), 42),
                    |_| panic!("tracked field needs no lookup"),
                    |_| false,
                    || {},
                );
                let setup = || {
                    if during_setup {
                        field.set(FieldKind::Secure);
                    }
                };
                let mut typed = 0;
                let result = if wayland {
                    guarded_wayland(check, |ready| {
                        setup();
                        while typed < 8 {
                            if !ready() {
                                return Err(VkError::FocusMoved { typed, total: 8 });
                            }
                            typed += 4;
                            field.set(FieldKind::Secure);
                        }
                        Ok(typed)
                    })
                } else {
                    guarded_uinput(
                        "abcdefgh",
                        check,
                        || {
                            setup();
                            Ok(())
                        },
                        |_, batch| {
                            typed += batch.len();
                            field.set(FieldKind::Secure);
                            Ok(batch.len())
                        },
                    )
                };
                assert_eq!(typed, if during_setup { 0 } else { 4 });
                assert_eq!(
                    result,
                    Err(if during_setup {
                        InjectError::SecureField
                    } else {
                        InjectError::PartialSecureField
                    })
                );
            }
        }
    }

    #[test]
    fn one_lookup_per_delivery_rechecks_credentials_and_live_tracker() {
        use std::cell::Cell;
        let latest = Cell::new(None);
        let prompt = Cell::new(false);
        let lookups = Cell::new(0);
        let mut check = batch_guard(
            window("A"),
            UnknownFieldPolicy::Strict,
            || window("A"),
            || latest.get(),
            |pid| {
                lookups.set(lookups.get() + 1);
                obs(FieldKind::Editable, pid)
            },
            |_| prompt.get(),
            || {},
        );
        assert_eq!(check(), Ok(()));
        assert_eq!(check(), Ok(()));
        prompt.set(true);
        assert_eq!(check(), Err(InjectError::SecureField));
        prompt.set(false);
        latest.set(obs(FieldKind::Secure, 7));
        assert_eq!(check(), Err(InjectError::SecureField));
        assert_eq!(lookups.get(), 1);
    }

    #[test]
    fn final_check_respects_unknown_policy_and_original_window_after_lookup() {
        for policy in [UnknownFieldPolicy::Lenient, UnknownFieldPolicy::Strict] {
            let warned = std::cell::Cell::new(false);
            let mut check = batch_guard(
                window("A"),
                policy,
                || window("A"),
                || None,
                |_| None,
                |_| false,
                || warned.set(true),
            );
            assert_eq!(
                check(),
                if policy == UnknownFieldPolicy::Strict {
                    Err(InjectError::SecureField)
                } else {
                    Ok(())
                }
            );
            assert_eq!(warned.get(), policy == UnknownFieldPolicy::Lenient);
        }
        let active = std::cell::Cell::new("A");
        let mut check = batch_guard(
            window("A"),
            UnknownFieldPolicy::Lenient,
            || window(active.get()),
            || None,
            |pid| {
                active.set("B");
                obs(FieldKind::Editable, pid)
            },
            |_| false,
            || {},
        );
        assert_eq!(check(), Err(InjectError::Unavailable));
    }

    #[test]
    fn definite_zero_send_errors_are_available_for_retry() {
        for error in [
            VkError::Keymap("untypable".into()),
            VkError::Protocol("setup".into()),
            VkError::ModifiersHeld {
                modifiers: "ALT".into(),
                typed: 0,
                total: 8,
            },
        ] {
            assert_eq!(
                guarded_wayland(|| Ok(()), |_| Err(error)),
                Err(InjectError::Unavailable)
            );
        }
        for text in ["hello ✓", "abc"] {
            let result = guarded_uinput(
                text,
                || panic!("no device"),
                || {
                    assert_eq!(text, "abc", "unsupported text must not open a keyboard");
                    Err::<(), _>(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
                },
                |_, _| panic!("no device"),
            );
            assert_eq!(result, Err(InjectError::Unavailable));
        }
        let partial = guarded_wayland(
            || Ok(()),
            |ready| {
                assert!(ready());
                Err(VkError::ModifiersHeld {
                    modifiers: "ALT".into(),
                    typed: 4,
                    total: 8,
                })
            },
        );
        assert!(matches!(partial, Err(InjectError::Message(_))));
    }

    #[test]
    fn same_process_trusts_the_accessibility_verdict() {
        let window = CompositorFocus::Window { pid: Some(42) };
        assert_eq!(
            classify_focus(obs(FieldKind::Editable, 42), window),
            FieldKind::Editable
        );
        assert_eq!(
            classify_focus(obs(FieldKind::Secure, 42), window),
            FieldKind::Secure
        );
        assert_eq!(
            classify_focus(obs(FieldKind::NoTarget, 42), window),
            FieldKind::NoTarget
        );
    }

    #[test]
    fn stale_editable_from_another_app_cannot_vouch_for_the_focused_window() {
        // User typed in gedit (pid 42), then switched to an opaque terminal (7).
        assert_eq!(
            classify_focus(
                obs(FieldKind::Editable, 42),
                CompositorFocus::Window { pid: Some(7) }
            ),
            FieldKind::Unknown
        );
    }

    #[test]
    fn opaque_or_pidless_focus_is_unknown() {
        assert_eq!(
            classify_focus(None, CompositorFocus::Window { pid: Some(7) }),
            FieldKind::Unknown
        );
        assert_eq!(
            classify_focus(
                obs(FieldKind::Editable, 7),
                CompositorFocus::Window { pid: None }
            ),
            FieldKind::Unknown
        );
        assert_eq!(
            classify_focus(obs(FieldKind::Editable, 7), CompositorFocus::NoWindow),
            FieldKind::Unknown
        );
    }

    #[test]
    fn active_lookup_runs_only_when_events_cannot_vouch() {
        let window = CompositorFocus::Window { pid: Some(42) };
        // No observation at all (field focused before the tracker started).
        assert_eq!(lookup_pid(None, window), Some(42));
        // Observation from another process (stale).
        assert_eq!(lookup_pid(obs(FieldKind::Editable, 7), window), Some(42));
        // A pid-less observation cannot vouch either.
        let pidless = Some(FocusObservation {
            kind: FieldKind::Editable,
            pid: None,
        });
        assert_eq!(lookup_pid(pidless, window), Some(42));
        // A fresh observation from the focused process is trusted as-is.
        assert_eq!(lookup_pid(obs(FieldKind::Secure, 42), window), None);
        // Nothing to search without a compositor-known pid.
        assert_eq!(
            lookup_pid(None, CompositorFocus::Window { pid: None }),
            None
        );
        assert_eq!(lookup_pid(None, CompositorFocus::NoWindow), None);
        assert_eq!(lookup_pid(None, CompositorFocus::Unavailable), None);
    }

    #[test]
    fn without_compositor_truth_only_secure_is_honoured() {
        // GNOME/KDE Wayland: a Secure observation still refuses (fail-safe)…
        assert_eq!(
            classify_focus(obs(FieldKind::Secure, 1), CompositorFocus::Unavailable),
            FieldKind::Secure
        );
        // …but an Editable one cannot upgrade an unverifiable target.
        assert_eq!(
            classify_focus(obs(FieldKind::Editable, 1), CompositorFocus::Unavailable),
            FieldKind::Unknown
        );
        assert_eq!(
            classify_focus(None, CompositorFocus::Unavailable),
            FieldKind::Unknown
        );
    }

    #[test]
    fn secure_observation_never_downgrades_on_layer_surface_or_helper_pid() {
        // Layer-shell polkit/pinentry dialogs report NoWindow on Hyprland.
        assert_eq!(
            classify_focus(obs(FieldKind::Secure, 999), CompositorFocus::NoWindow),
            FieldKind::Secure
        );
        // Out-of-process credential agent PID differs from parent window PID.
        assert_eq!(
            classify_focus(
                obs(FieldKind::Secure, 999),
                CompositorFocus::Window { pid: Some(42) }
            ),
            FieldKind::Secure
        );
        assert_eq!(
            classify_focus(
                obs(FieldKind::Secure, 999),
                CompositorFocus::Window { pid: None }
            ),
            FieldKind::Secure
        );
    }

    #[test]
    fn credential_prompt_comms_are_flagged_as_secure() {
        assert!(is_credential_prompt_comm("sudo\n"));
        assert!(is_credential_prompt_comm("pinentry-curses"));
        assert!(is_credential_prompt_comm("hyprpolkitagent"));
        assert!(is_credential_prompt_comm("ssh-askpass"));
        assert!(!is_credential_prompt_comm("nvim"));
        assert!(!is_credential_prompt_comm("zsh"));
    }
}
