//! Clean: RawFinal + dial + profile -> CleanFinal.
//!
//! `CleanupDial::Light` runs the non-generative `SpanCrf` token-sequence tagger
//! and lexical subset gate (`span_crf`, ADR-0026): `< 50 ms` on CPU, zero
//! external LLM daemon, and a structural 0% word-hallucination guarantee.
//! `CleanupDial::Full` currently shares the `SpanCrf` floor until an opt-in
//! profile rewrite backend is explicitly configured; `CleanupDial::Raw`
//! bypasses the module entirely at the pipeline boundary.

pub mod span_crf;

use crate::events::{CleanupDial, SessionEvent, SessionId};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CleanedTranscript {
    pub text: String,
    pub dial: CleanupDial,
}

/// Clean transcript text for the selected dial. Raw is returned untouched so
/// callers can use this helper in previews/tests; the runtime pipeline uses
/// [`clean_final_event`] so Raw emits no cleanup event.
pub fn clean_text(raw: &str, dial: CleanupDial) -> CleanedTranscript {
    match dial {
        CleanupDial::Raw => CleanedTranscript {
            text: raw.to_string(),
            dial,
        },
        CleanupDial::Light | CleanupDial::Full => CleanedTranscript {
            text: span_crf::SpanCrfPipeline::default_light().clean(raw),
            dial,
        },
    }
}

/// Convert a `RawFinal` payload into a `CleanFinal` event. Raw mode bypasses
/// cleanup entirely, preserving the event contract and the user's verbatim text.
pub fn clean_final_event(id: SessionId, raw: &str, dial: CleanupDial) -> Option<SessionEvent> {
    if dial == CleanupDial::Raw {
        return None;
    }

    let cleaned = clean_text(raw, dial);
    Some(SessionEvent::CleanFinal {
        id,
        text: cleaned.text,
        dial: cleaned.dial,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ulid::Ulid;

    fn sid() -> SessionId {
        SessionId::new(Ulid::new())
    }

    #[test]
    fn raw_mode_returns_untouched_text_and_emits_no_clean_final() {
        let raw = "um leave this exactly as spoken";

        assert_eq!(
            clean_text(raw, CleanupDial::Raw),
            CleanedTranscript {
                text: raw.to_string(),
                dial: CleanupDial::Raw
            }
        );
        assert_eq!(clean_final_event(sid(), raw, CleanupDial::Raw), None);
    }

    #[test]
    fn light_removes_fillers_dedupes_and_formats_punctuation() {
        let cleaned = clean_text(
            "um send send the build comma you know then ship it period",
            CleanupDial::Light,
        );

        assert_eq!(
            cleaned,
            CleanedTranscript {
                text: "Send the build, then ship it.".to_string(),
                dial: CleanupDial::Light
            }
        );
    }

    #[test]
    fn light_collapses_simple_self_correction_markers() {
        let cleaned = clean_text("schedule it for Tuesday no wait Friday", CleanupDial::Light);

        assert_eq!(cleaned.text, "Schedule it for Friday.");
    }

    #[test]
    fn light_handles_spoken_newlines() {
        let cleaned = clean_text("first line new line second line", CleanupDial::Light);

        assert_eq!(cleaned.text, "First line\nSecond line.");
    }

    #[test]
    fn full_currently_uses_the_same_rule_floor_without_authoring() {
        let cleaned = clean_text("uh write write the note period", CleanupDial::Full);

        assert_eq!(
            cleaned,
            CleanedTranscript {
                text: "Write the note.".to_string(),
                dial: CleanupDial::Full
            }
        );
    }

    #[test]
    fn clean_final_event_preserves_session_id_and_dial() {
        let id = sid();

        assert_eq!(
            clean_final_event(id, "hello comma world", CleanupDial::Light),
            Some(SessionEvent::CleanFinal {
                id,
                text: "Hello, world.".to_string(),
                dial: CleanupDial::Light,
            })
        );
    }
}
