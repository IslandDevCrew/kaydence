//! One replaceable safety deadline for the desktop recorder. This worker
//! never owns the microphone and never wakes periodically when idle.
use crate::events::SessionId;
use crate::hotkeys::control::CONTROL_CAPTURE_LIMIT_MS;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

pub(super) struct CaptureTimer(Sender<Option<(SessionId, Duration)>>);

impl CaptureTimer {
    pub(super) fn start(
        origin: Instant,
        mut stop: impl FnMut(SessionId) + Send + 'static,
    ) -> std::io::Result<Self> {
        let (tx, rx) = mpsc::channel::<Option<(SessionId, Duration)>>();
        std::thread::Builder::new()
            .name("dictation-limit".into())
            .spawn(move || {
                let mut pending: Option<(SessionId, Duration)> = None;
                loop {
                    pending = match pending {
                        None => match rx.recv() {
                            Ok(next) => next,
                            Err(_) => return,
                        },
                        Some((id, deadline)) => {
                            let wait = deadline.saturating_sub(origin.elapsed());
                            match rx.recv_timeout(wait) {
                                Ok(next) => next,
                                Err(RecvTimeoutError::Disconnected) => return,
                                Err(RecvTimeoutError::Timeout) => {
                                    stop(id);
                                    None
                                }
                            }
                        }
                    };
                }
            })?;
        Ok(Self(tx))
    }

    pub(super) fn arm(&self, id: SessionId, started_ms: u64) -> bool {
        let deadline = Duration::from_millis(started_ms.saturating_add(CONTROL_CAPTURE_LIMIT_MS));
        self.0.send(Some((id, deadline))).is_ok()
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
        assert!(timer.arm(previous, 0));
        timer.cancel();
        timer.0.send(Some((current, Duration::ZERO))).unwrap();
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)), Ok(current));
    }
}
