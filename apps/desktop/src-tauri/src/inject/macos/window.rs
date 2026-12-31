//! One local worker retains and compares AX proxies. The recorder, draft
//! worker and Held queue share only a token. A blocked foreground app may
//! cause a Hold, but cannot make a late reply establish a new destination.

use super::{
    axui_element_create_system_wide, axui_element_get_type_id, cf_equal, cf_get_type_id,
    copy_attribute, OwnedCfType,
};
use std::sync::{
    mpsc::{self, RecvTimeoutError, SyncSender},
    Arc, OnceLock, Weak,
};
use std::time::{Duration, Instant};

struct Query {
    token: Weak<()>,
    capture: bool,
    expires: Instant,
    reply: SyncSender<bool>,
}

#[derive(Clone)]
pub(in crate::inject) struct WindowPin {
    token: Arc<()>,
    worker: SyncSender<Query>,
}

impl WindowPin {
    fn focused() -> Option<OwnedCfType> {
        let system = OwnedCfType::new(unsafe { axui_element_create_system_wide() })?;
        let app = copy_attribute(system.as_ax(), "AXFocusedApplication").ok()?;
        if unsafe { cf_get_type_id(app.as_type()) != axui_element_get_type_id() } {
            return None;
        }
        let window = copy_attribute(app.as_ax(), "AXFocusedWindow").ok()?;
        (unsafe { cf_get_type_id(window.as_type()) == axui_element_get_type_id() })
            .then_some(window)
    }

    pub(in crate::inject) fn capture() -> Option<Self> {
        static WORKER: OnceLock<Option<SyncSender<Query>>> = OnceLock::new();
        let worker = WORKER
            .get_or_init(|| {
                spawn(Self::focused, |a, b| unsafe {
                    cf_equal(a.as_type(), b.as_type()) != 0
                })
            })
            .as_ref()?;
        let pin = Self {
            token: Arc::new(()),
            worker: worker.clone(),
        };
        pin.probe(true, Duration::from_millis(20)).then_some(pin)
    }

    pub(in crate::inject) fn matches_current(&self) -> bool {
        self.probe(false, Duration::from_millis(45))
    }

    fn probe(&self, capture: bool, budget: Duration) -> bool {
        let (reply, answer) = mpsc::sync_channel(1);
        let expires = Instant::now() + budget;
        let query = Query {
            token: Arc::downgrade(&self.token),
            capture,
            expires,
            reply,
        };
        self.worker.try_send(query).is_ok()
            && answer
                .recv_timeout(expires.saturating_duration_since(Instant::now()))
                .unwrap_or(false)
            && Instant::now() <= expires
    }
}

// Neither the current AX object nor any saved object ever crosses a thread.
// The bounded queue avoids accumulating queries while an app is unresponsive.
fn spawn<T: 'static>(
    mut read: impl FnMut() -> Option<T> + Send + 'static,
    same: impl Fn(&T, &T) -> bool + Send + 'static,
) -> Option<SyncSender<Query>> {
    let (send, queries) = mpsc::sync_channel::<Query>(1);
    std::thread::Builder::new()
        .name("window-focus".into())
        .spawn(move || {
            let mut pins: Vec<(Weak<()>, T)> = Vec::new();
            loop {
                pins.retain(|(key, _)| key.strong_count() > 0);
                let request = if pins.is_empty() {
                    let Ok(request) = queries.recv() else { return };
                    request
                } else {
                    match queries.recv_timeout(Duration::from_secs(2)) {
                        Ok(request) => request,
                        Err(RecvTimeoutError::Timeout) => continue,
                        Err(RecvTimeoutError::Disconnected) => return,
                    }
                };
                if request.expires < Instant::now() || request.token.strong_count() == 0 {
                    continue;
                }
                let ok = read().is_some_and(|current| {
                    if request.expires < Instant::now() {
                        return false;
                    }
                    if let Some((_, saved)) =
                        pins.iter().find(|(key, _)| key.ptr_eq(&request.token))
                    {
                        !request.capture && same(saved, &current)
                    } else if request.capture {
                        pins.push((request.token, current));
                        true
                    } else {
                        false
                    }
                });
                let _ = request.reply.try_send(ok);
            }
        })
        .ok()?;
    Some(send)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn same_window_can_be_rechecked_but_a_late_result_cannot_rebind_it() {
        let number = Arc::new(AtomicUsize::new(1));
        let current = number.clone();
        let worker = spawn(move || Some(current.load(Ordering::SeqCst)), |a, b| a == b).unwrap();
        let first = WindowPin {
            token: Arc::new(()),
            worker: worker.clone(),
        };
        let budget = Duration::from_secs(1);
        assert!(first.probe(true, budget));
        assert!(first.clone().probe(false, budget));
        number.store(2, Ordering::SeqCst);
        assert!(!first.probe(false, budget));
        assert!(!first.probe(true, budget));
        let second = WindowPin {
            token: Arc::new(()),
            worker,
        };
        assert!(second.probe(true, budget));
        number.store(1, Ordering::SeqCst);
        assert!(!second.probe(false, budget));
        assert!(first.probe(false, budget));
    }

    #[test]
    fn timed_out_request_leaves_no_window_for_a_later_comparison() {
        let (release, gate) = mpsc::channel();
        let mut first = true;
        let once = move || {
            if first {
                first = false;
                let _ = gate.recv_timeout(Duration::from_secs(2));
            }
            Some(1)
        };
        let worker = spawn(once, |a, b| a == b).unwrap();
        let pin = WindowPin {
            token: Arc::new(()),
            worker,
        };
        assert!(!pin.probe(true, Duration::from_millis(5)));
        let _ = release.send(());
        assert!(!pin.probe(false, Duration::from_secs(3)));
    }
}
