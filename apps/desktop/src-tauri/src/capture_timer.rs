//! One replaceable safety deadline for the desktop recorder. This worker
//! never owns the microphone and never wakes periodically when idle.
use crate::audio::InputCutoff;
use crate::events::SessionId;
use crate::hotkeys::control::CONTROL_CAPTURE_LIMIT_MS;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

struct Deadline {
    at: Duration,
    cutoff: Option<InputCutoff>,
    // A normal release already scheduled the finalizer. Only the hard
    // capture limit needs to synthesize a release of its own.
    stop: Option<SessionId>,
}

pub(super) struct CaptureTimer(Sender<Option<Deadline>>);

impl CaptureTimer {
    pub(super) fn start(
        origin: Instant,
        mut stop: impl FnMut(SessionId) + Send + 'static,
    ) -> std::io::Result<Self> {
        let (tx, rx) = mpsc::channel::<Option<Deadline>>();
        std::thread::Builder::new()
            .name("dictation-limit".into())
            .spawn(move || {
                let mut pending: Option<Deadline> = None;
                loop {
                    pending = match pending {
                        None => match rx.recv() {
                            Ok(next) => next,
                            Err(_) => return,
                        },
                        Some(deadline) => {
                            let wait = deadline.at.saturating_sub(origin.elapsed());
                            match rx.recv_timeout(wait) {
                                Ok(next) => next,
                                Err(RecvTimeoutError::Disconnected) => {
                                    if let Some(gate) = deadline.cutoff {
                                        gate.close();
                                    }
                                    return;
                                }
                                Err(RecvTimeoutError::Timeout) => {
                                    if let Some(gate) = deadline.cutoff {
                                        gate.close();
                                    }
                                    if let Some(id) = deadline.stop {
                                        stop(id);
                                    }
                                    None
                                }
                            }
                        }
                    };
                }
            })?;
        Ok(Self(tx))
    }

    pub(super) fn arm(&self, id: SessionId, started_ms: u64, cutoff: Option<InputCutoff>) -> bool {
        let at = Duration::from_millis(started_ms.saturating_add(CONTROL_CAPTURE_LIMIT_MS));
        self.0
            .send(Some(Deadline {
                at,
                cutoff,
                stop: Some(id),
            }))
            .is_ok()
    }

    /// Replace the long watchdog with the original absolute tail deadline
    /// before any blocking preview or accessibility work can delay release.
    pub(super) fn end_tail(&self, ends_ms: u64, cutoff: InputCutoff) {
        let request = Deadline {
            at: Duration::from_millis(ends_ms),
            cutoff: Some(cutoff.clone()),
            stop: None,
        };
        if self.0.send(Some(request)).is_err() {
            cutoff.close();
        }
    }

    pub(super) fn cancel(&self) {
        let _ = self.0.send(None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_limit_can_be_cancelled_and_replaced_without_waiting_five_minutes() {
        let (tx, rx) = mpsc::channel();
        let timer = CaptureTimer::start(Instant::now(), move |id| tx.send(id).unwrap()).unwrap();
        let previous = SessionId::new(ulid::Ulid::new());
        let current = SessionId::new(ulid::Ulid::new());
        assert!(timer.arm(previous, 0, None));
        timer.cancel();
        let cutoff = InputCutoff::default();
        timer
            .0
            .send(Some(Deadline {
                at: Duration::ZERO,
                cutoff: Some(cutoff.clone()),
                stop: Some(current),
            }))
            .unwrap();
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)), Ok(current));
        assert!(cutoff.closed());
    }

    #[test]
    fn tail_cutoff_does_not_wait_for_the_recorder_or_close_another_input() {
        let first = InputCutoff::default();
        let next = InputCutoff::default();
        let (tx, rx) = mpsc::channel();
        let timer = CaptureTimer::start(Instant::now(), move |id| tx.send(id).unwrap()).unwrap();
        let id = SessionId::new(ulid::Ulid::new());
        assert!(timer.arm(id, 0, Some(first.clone())));
        timer.end_tail(25, first.clone());
        // The runtime can be occupied with the release-edge field lookup.
        let start = Instant::now();
        while !first.closed() && start.elapsed() < Duration::from_secs(2) {
            std::thread::sleep(Duration::from_millis(3));
        }
        assert!(first.closed());
        assert!(!next.closed());
        assert!(rx.try_recv().is_err());
    }
}
