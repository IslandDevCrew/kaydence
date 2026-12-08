//! Token-level sequence-labeling cleanup (`SpanCrf`, ADR-0026).
//!
//! Replaces unconstrained generative LLM rewriting in `CleanupDial::Light` with
//! non-generative token sequence tagging + linear-chain CRF Viterbi decoding +
//! a strict post-render lexical subsequence gate (`enforce_subset_invariant`).
//!
//! By restricting cleanup to `SpanTag` edits over source tokens and verifying
//! that every lexical word in the rendered text is an ordered subsequence of
//! the raw ASR transcript, `Light` cleanup achieves a structural 0% word-
//! hallucination guarantee inside a `< 50 ms` CPU budget without an external
//! LLM daemon.

use std::sync::Arc;
use thiserror::Error;

/// Maximum latency budget for `CleanupDial::Light` on CPU (ADR-0026).
pub const SPAN_CRF_CPU_BUDGET_MS: u64 = 50;

/// Cardinality of the `SpanCrf` tagset.
pub const NUM_SPAN_TAGS: usize = 11;

/// Closed token-level edit tagset for non-generative transcript cleanup (ADR-0026).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum SpanTag {
    /// Retain the lexical token in the output stream (`K`).
    Keep = 0,
    /// Drop a discourse filler (`"um"`, `"you know"`) or immediate stutter (`F`).
    DropFiller = 1,
    /// Drop a retracted span and its self-correction repair marker (`R`).
    DropRepair = 2,
    /// Replace spoken command with `,` (`P_COMMA`).
    PunctComma = 3,
    /// Replace spoken command with `.` (`P_PERIOD`).
    PunctPeriod = 4,
    /// Replace spoken command with `?` (`P_QUESTION`).
    PunctQuestion = 5,
    /// Replace spoken command with `!` (`P_EXCLAM`).
    PunctExclamation = 6,
    /// Replace spoken command with `:` (`P_COLON`).
    PunctColon = 7,
    /// Replace spoken command with `;` (`P_SEMI`).
    PunctSemicolon = 8,
    /// Replace spoken command with `\n` (`P_NL`).
    PunctNewLine = 9,
    /// Replace spoken command with `\n\n` (`P_PARA`).
    PunctNewParagraph = 10,
}

impl SpanTag {
    pub const ALL: [SpanTag; NUM_SPAN_TAGS] = [
        Self::Keep,
        Self::DropFiller,
        Self::DropRepair,
        Self::PunctComma,
        Self::PunctPeriod,
        Self::PunctQuestion,
        Self::PunctExclamation,
        Self::PunctColon,
        Self::PunctSemicolon,
        Self::PunctNewLine,
        Self::PunctNewParagraph,
    ];

    pub const fn as_index(self) -> usize {
        self as usize
    }

    pub const fn from_index(index: usize) -> Option<Self> {
        match index {
            0 => Some(Self::Keep),
            1 => Some(Self::DropFiller),
            2 => Some(Self::DropRepair),
            3 => Some(Self::PunctComma),
            4 => Some(Self::PunctPeriod),
            5 => Some(Self::PunctQuestion),
            6 => Some(Self::PunctExclamation),
            7 => Some(Self::PunctColon),
            8 => Some(Self::PunctSemicolon),
            9 => Some(Self::PunctNewLine),
            10 => Some(Self::PunctNewParagraph),
            _ => None,
        }
    }

    pub const fn is_dropped(self) -> bool {
        matches!(self, Self::DropFiller | Self::DropRepair)
    }

    pub const fn is_sentence_boundary(self) -> bool {
        matches!(
            self,
            Self::PunctPeriod
                | Self::PunctQuestion
                | Self::PunctExclamation
                | Self::PunctNewLine
                | Self::PunctNewParagraph
        )
    }
}

/// Pre-parsed whitespace token from the raw ASR transcript.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceToken {
    /// Original whitespace-delimited slice from raw ASR output.
    pub raw: String,
    /// Trimmed lexical surface form (alphanumerics + apostrophes, preserving casing).
    pub display: String,
    /// ASCII-lowercased lexical key for cue matching.
    pub canonical: String,
    /// Trailing punctuation characters already attached by the ASR decoder.
    pub trailing_punct: Vec<char>,
}

impl SourceToken {
    pub fn has_trailing_sentence_end(&self) -> bool {
        self.trailing_punct
            .iter()
            .any(|ch| matches!(ch, '.' | '!' | '?'))
    }
}

/// Tokenize raw ASR text into [`SourceToken`] items without discarding casing or
/// attached punctuation.
pub fn tokenize_source(raw: &str) -> Vec<SourceToken> {
    raw.split_whitespace()
        .map(|piece| {
            let trimmed = piece.trim_matches(|ch: char| !ch.is_alphanumeric() && ch != '\'');
            let canonical = trimmed.to_ascii_lowercase();
            let mut trailing_punct = piece
                .chars()
                .rev()
                .take_while(|ch| matches!(ch, '.' | ',' | '?' | '!' | ':' | ';'))
                .collect::<Vec<_>>();
            trailing_punct.reverse();
            SourceToken {
                raw: piece.to_string(),
                display: trimmed.to_string(),
                canonical,
                trailing_punct,
            }
        })
        .collect()
}

/// Structural post-condition violation when cleaned text contains any word not
/// appearing in order in the raw transcript.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
#[error(
    "output word '{offending_word}' at output position {output_index} is not an ordered subsequence of raw input"
)]
pub struct SubsetViolation {
    pub offending_word: String,
    pub output_index: usize,
}

/// Errors surfaced by a [`SpanTagger`], CRF decoder, or post-render verification gate.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum SpanCrfError {
    #[error("tag count mismatch: got {actual} tags for {expected} source tokens")]
    LengthMismatch { expected: usize, actual: usize },

    #[error("non-finite CRF score at token {token_index}, tag {tag_index}")]
    NonFiniteScore {
        token_index: usize,
        tag_index: usize,
    },

    #[error("span tagger backend unavailable: {0}")]
    BackendUnavailable(String),

    #[error("subset invariant violated: {0}")]
    Subset(#[from] SubsetViolation),
}

/// Pluggable token-sequence tagger seam (`DeterministicSpanTagger` floor today;
/// ~30 MB INT8 quantized encoder feeding [`viterbi_decode`] drops in here without
/// touching pipeline callers).
pub trait SpanTagger: Send + Sync {
    fn name(&self) -> &'static str;

    fn tag(&self, tokens: &[SourceToken]) -> Result<Vec<SpanTag>, SpanCrfError>;
}

/// Linear-chain CRF Viterbi maximum-a-posteriori decoder over per-token tag
/// emission scores `[T, NUM_SPAN_TAGS]` and transition matrix `transitions[prev][curr]`.
pub fn viterbi_decode(
    emissions: &[[f32; NUM_SPAN_TAGS]],
    transitions: &[[f32; NUM_SPAN_TAGS]; NUM_SPAN_TAGS],
) -> Result<Vec<SpanTag>, SpanCrfError> {
    if emissions.is_empty() {
        return Ok(Vec::new());
    }

    for row in transitions {
        for (curr, score) in row.iter().enumerate() {
            if !score.is_finite() {
                return Err(SpanCrfError::NonFiniteScore {
                    token_index: 0,
                    tag_index: curr,
                });
            }
        }
    }

    let seq_len = emissions.len();
    let mut prev_scores = [0.0_f32; NUM_SPAN_TAGS];
    for (tag_idx, &score) in emissions[0].iter().enumerate() {
        if !score.is_finite() {
            return Err(SpanCrfError::NonFiniteScore {
                token_index: 0,
                tag_index: tag_idx,
            });
        }
        prev_scores[tag_idx] = score;
    }

    let mut backpointers = vec![[0_usize; NUM_SPAN_TAGS]; seq_len];

    for (t, emission) in emissions.iter().enumerate().skip(1) {
        let mut next_scores = [f32::NEG_INFINITY; NUM_SPAN_TAGS];
        for (curr, &emit_score) in emission.iter().enumerate() {
            if !emit_score.is_finite() {
                return Err(SpanCrfError::NonFiniteScore {
                    token_index: t,
                    tag_index: curr,
                });
            }
            let mut best_prev = 0_usize;
            let mut best_score = f32::NEG_INFINITY;
            for (prev, &prev_score) in prev_scores.iter().enumerate() {
                let candidate = prev_score + transitions[prev][curr] + emit_score;
                if candidate > best_score {
                    best_score = candidate;
                    best_prev = prev;
                }
            }
            next_scores[curr] = best_score;
            backpointers[t][curr] = best_prev;
        }
        prev_scores = next_scores;
    }

    let mut best_last = 0_usize;
    let mut best_final_score = prev_scores[0];
    for (tag_idx, &score) in prev_scores.iter().enumerate().skip(1) {
        if score > best_final_score {
            best_final_score = score;
            best_last = tag_idx;
        }
    }

    let mut path_indices = vec![0_usize; seq_len];
    path_indices[seq_len - 1] = best_last;
    for t in (1..seq_len).rev() {
        path_indices[t - 1] = backpointers[t][path_indices[t]];
    }

    let mut decoded = Vec::with_capacity(seq_len);
    for idx in path_indices {
        decoded.push(SpanTag::from_index(idx).unwrap_or(SpanTag::Keep));
    }
    Ok(decoded)
}

/// Linguistic CRF transition prior penalizing malformed consecutive punctuation
/// bursts while encouraging contiguous repair and filler spans.
pub fn default_crf_transitions() -> [[f32; NUM_SPAN_TAGS]; NUM_SPAN_TAGS] {
    let mut matrix = [[0.0_f32; NUM_SPAN_TAGS]; NUM_SPAN_TAGS];
    let repair = SpanTag::DropRepair.as_index();
    let filler = SpanTag::DropFiller.as_index();
    matrix[repair][repair] = 0.35;
    matrix[filler][filler] = 0.15;

    let punct_indices = [
        SpanTag::PunctComma.as_index(),
        SpanTag::PunctPeriod.as_index(),
        SpanTag::PunctQuestion.as_index(),
        SpanTag::PunctExclamation.as_index(),
        SpanTag::PunctColon.as_index(),
        SpanTag::PunctSemicolon.as_index(),
    ];
    for &p1 in &punct_indices {
        for &p2 in &punct_indices {
            matrix[p1][p2] = -2.5;
        }
        matrix[SpanTag::PunctNewLine.as_index()][p1] = -2.5;
        matrix[SpanTag::PunctNewParagraph.as_index()][p1] = -2.5;
    }
    matrix
}

/// Dependency-free deterministic span tagger implementing filler stripping,
/// consecutive stutter dedupe, multi-cue self-correction span retraction, and
/// spoken punctuation tagging in `< 1 ms` on CPU.
#[derive(Debug, Default, Clone, Copy)]
pub struct DeterministicSpanTagger;

impl SpanTagger for DeterministicSpanTagger {
    fn name(&self) -> &'static str {
        "deterministic-span-crf-v1"
    }

    fn tag(&self, tokens: &[SourceToken]) -> Result<Vec<SpanTag>, SpanCrfError> {
        let mut tags = vec![SpanTag::Keep; tokens.len()];
        let mut index = 0;

        while index < tokens.len() {
            // Multi-token discourse fillers (2 words).
            if phrase_at(tokens, index, &["you", "know"])
                || phrase_at(tokens, index, &["i", "mean"])
                || phrase_at(tokens, index, &["sort", "of"])
                || phrase_at(tokens, index, &["kind", "of"])
            {
                tags[index] = SpanTag::DropFiller;
                tags[index + 1] = SpanTag::DropFiller;
                index += 2;
                continue;
            }

            // 3-word self-correction marker: "sorry i meant" -> retract trailing span.
            if phrase_at(tokens, index, &["sorry", "i", "meant"]) {
                retract_trailing_replaced_span(tokens, &mut tags, index);
                tags[index] = SpanTag::DropRepair;
                tags[index + 1] = SpanTag::DropRepair;
                tags[index + 2] = SpanTag::DropRepair;
                index += 3;
                continue;
            }

            // 2-word self-correction markers: "no wait", "or rather" -> retract trailing span.
            if phrase_at(tokens, index, &["no", "wait"])
                || phrase_at(tokens, index, &["or", "rather"])
            {
                retract_trailing_replaced_span(tokens, &mut tags, index);
                tags[index] = SpanTag::DropRepair;
                tags[index + 1] = SpanTag::DropRepair;
                index += 2;
                continue;
            }

            // 2-word clause-level retraction: "scratch that", "never mind".
            if phrase_at(tokens, index, &["scratch", "that"]) {
                retract_current_clause(tokens, &mut tags, index);
                tags[index] = SpanTag::DropRepair;
                tags[index + 1] = SpanTag::DropRepair;
                index += 2;
                continue;
            }

            // 2-word spoken formatting & punctuation commands.
            if let Some(punct_tag) = two_word_punctuation_tag(tokens, index) {
                tags[index] = punct_tag;
                tags[index + 1] = SpanTag::DropFiller;
                index += 2;
                continue;
            }

            let canonical = tokens[index].canonical.as_str();
            if canonical.is_empty() || is_single_filler(canonical) {
                tags[index] = SpanTag::DropFiller;
                index += 1;
                continue;
            }

            if canonical == "actually" {
                retract_trailing_replaced_span(tokens, &mut tags, index);
                tags[index] = SpanTag::DropRepair;
                index += 1;
                continue;
            }

            if let Some(punct_tag) = single_word_punctuation_tag(canonical) {
                tags[index] = punct_tag;
                index += 1;
                continue;
            }

            // Immediate consecutive stutter dedupe (e.g. "send send", "write write")
            // when no punctuation intervened between the two identical words.
            if is_immediate_stutter(tokens, &tags, index) {
                tags[index] = SpanTag::DropFiller;
                index += 1;
                continue;
            }

            tags[index] = SpanTag::Keep;
            index += 1;
        }

        Ok(tags)
    }
}

fn phrase_at(tokens: &[SourceToken], start: usize, expected: &[&str]) -> bool {
    tokens
        .get(start..start + expected.len())
        .is_some_and(|slice| {
            slice
                .iter()
                .zip(expected.iter())
                .all(|(tok, exp)| tok.canonical == *exp)
        })
}

fn is_single_filler(word: &str) -> bool {
    matches!(word, "um" | "uh" | "er" | "erm" | "ah")
}

fn two_word_punctuation_tag(tokens: &[SourceToken], index: usize) -> Option<SpanTag> {
    if phrase_at(tokens, index, &["new", "paragraph"]) {
        Some(SpanTag::PunctNewParagraph)
    } else if phrase_at(tokens, index, &["new", "line"]) {
        Some(SpanTag::PunctNewLine)
    } else if phrase_at(tokens, index, &["question", "mark"]) {
        Some(SpanTag::PunctQuestion)
    } else if phrase_at(tokens, index, &["exclamation", "mark"]) {
        Some(SpanTag::PunctExclamation)
    } else if phrase_at(tokens, index, &["full", "stop"]) {
        Some(SpanTag::PunctPeriod)
    } else {
        None
    }
}

fn single_word_punctuation_tag(word: &str) -> Option<SpanTag> {
    match word {
        "comma" => Some(SpanTag::PunctComma),
        "period" => Some(SpanTag::PunctPeriod),
        "colon" => Some(SpanTag::PunctColon),
        "semicolon" => Some(SpanTag::PunctSemicolon),
        _ => None,
    }
}

fn is_replacement_anchor(word: &str) -> bool {
    matches!(
        word,
        "to" | "for" | "on" | "at" | "is" | "are" | "was" | "were" | "be" | "as" | "with"
    )
}

fn is_immediate_stutter(tokens: &[SourceToken], tags: &[SpanTag], current: usize) -> bool {
    let candidate = &tokens[current].display;
    if candidate.is_empty() {
        return false;
    }
    for prev in (0..current).rev() {
        match tags[prev] {
            SpanTag::DropFiller | SpanTag::DropRepair => continue,
            SpanTag::Keep => {
                if !tokens[prev].trailing_punct.is_empty() {
                    return false;
                }
                return tokens[prev].display.eq_ignore_ascii_case(candidate);
            }
            _ => return false,
        }
    }
    false
}

fn retract_current_clause(tokens: &[SourceToken], tags: &mut [SpanTag], before: usize) {
    for idx in (0..before).rev() {
        if tags[idx].is_dropped() {
            continue;
        }
        if tags[idx].is_sentence_boundary()
            || (tags[idx] == SpanTag::Keep && tokens[idx].has_trailing_sentence_end())
        {
            break;
        }
        tags[idx] = SpanTag::DropRepair;
    }
}

fn retract_trailing_replaced_span(tokens: &[SourceToken], tags: &mut [SpanTag], before: usize) {
    // Strip trailing soft punctuation tags (comma / colon / semicolon) first.
    for idx in (0..before).rev() {
        if tags[idx].is_dropped() {
            continue;
        }
        if matches!(
            tags[idx],
            SpanTag::PunctComma | SpanTag::PunctColon | SpanTag::PunctSemicolon
        ) {
            tags[idx] = SpanTag::DropRepair;
            continue;
        }
        break;
    }

    // Locate the last active `Keep` word in the current clause.
    let mut last_keep = None;
    for idx in (0..before).rev() {
        if tags[idx].is_dropped() {
            continue;
        }
        if tags[idx].is_sentence_boundary() {
            return;
        }
        if tags[idx] == SpanTag::Keep {
            if tokens[idx].has_trailing_sentence_end() {
                return;
            }
            last_keep = Some(idx);
            break;
        }
    }
    let Some(last_keep_idx) = last_keep else {
        return;
    };

    // Scan backward within the current sentence for a grammatical replacement
    // anchor ("for Tuesday no wait Friday" -> anchor at "for", retract "Tuesday").
    let mut anchor_idx = None;
    for idx in (0..last_keep_idx).rev() {
        if tags[idx].is_dropped() {
            continue;
        }
        if tags[idx].is_sentence_boundary()
            || (tags[idx] == SpanTag::Keep && tokens[idx].has_trailing_sentence_end())
        {
            break;
        }
        if tags[idx] == SpanTag::Keep && is_replacement_anchor(&tokens[idx].canonical) {
            anchor_idx = Some(idx);
            break;
        }
    }

    let retract_from = anchor_idx.map_or(last_keep_idx, |anchor| anchor + 1);
    for tag in tags.iter_mut().take(before).skip(retract_from) {
        if !tag.is_dropped() {
            *tag = SpanTag::DropRepair;
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum OutputUnit {
    Word(String),
    Punctuation(char),
    LineBreak,
    ParagraphBreak,
}

/// Render a tagged token stream into formatted text without inventing any
/// lexical words beyond `SpanTag::Keep` items in `tokens`.
pub fn render_tagged_tokens(
    tokens: &[SourceToken],
    tags: &[SpanTag],
) -> Result<String, SpanCrfError> {
    if tokens.len() != tags.len() {
        return Err(SpanCrfError::LengthMismatch {
            expected: tokens.len(),
            actual: tags.len(),
        });
    }

    let mut units = Vec::with_capacity(tokens.len());
    for (token, &tag) in tokens.iter().zip(tags.iter()) {
        match tag {
            SpanTag::Keep => {
                if !token.display.is_empty() {
                    units.push(OutputUnit::Word(token.display.clone()));
                    for &punct in &token.trailing_punct {
                        push_punctuation(&mut units, punct);
                    }
                }
            }
            SpanTag::DropFiller | SpanTag::DropRepair => {}
            SpanTag::PunctComma => push_punctuation(&mut units, ','),
            SpanTag::PunctPeriod => push_punctuation(&mut units, '.'),
            SpanTag::PunctQuestion => push_punctuation(&mut units, '?'),
            SpanTag::PunctExclamation => push_punctuation(&mut units, '!'),
            SpanTag::PunctColon => push_punctuation(&mut units, ':'),
            SpanTag::PunctSemicolon => push_punctuation(&mut units, ';'),
            SpanTag::PunctNewLine => push_line_break(&mut units, false),
            SpanTag::PunctNewParagraph => push_line_break(&mut units, true),
        }
    }

    Ok(finish_sentence(render_units(&units)))
}

fn push_punctuation(units: &mut Vec<OutputUnit>, punct: char) {
    while matches!(units.last(), Some(OutputUnit::Punctuation(_))) {
        units.pop();
    }
    if matches!(units.last(), Some(OutputUnit::Word(_))) {
        units.push(OutputUnit::Punctuation(punct));
    }
}

fn push_line_break(units: &mut Vec<OutputUnit>, paragraph: bool) {
    while matches!(units.last(), Some(OutputUnit::Punctuation(',' | ':' | ';'))) {
        units.pop();
    }
    match units.last() {
        None | Some(OutputUnit::ParagraphBreak) => {}
        Some(OutputUnit::LineBreak) => {
            if paragraph {
                units.pop();
                units.push(OutputUnit::ParagraphBreak);
            }
        }
        _ => {
            units.push(if paragraph {
                OutputUnit::ParagraphBreak
            } else {
                OutputUnit::LineBreak
            });
        }
    }
}

fn render_units(units: &[OutputUnit]) -> String {
    let mut out = String::new();
    let mut capitalize_next = true;

    for unit in units {
        match unit {
            OutputUnit::Word(word) => {
                if !out.is_empty() && !out.ends_with([' ', '\n']) {
                    out.push(' ');
                }
                if capitalize_next {
                    out.push_str(&capitalize_first(word));
                    capitalize_next = false;
                } else {
                    out.push_str(word);
                }
            }
            OutputUnit::Punctuation(punct) => {
                trim_trailing_spaces(&mut out);
                out.push(*punct);
                capitalize_next = matches!(punct, '.' | '!' | '?');
            }
            OutputUnit::LineBreak => {
                trim_trailing_spaces(&mut out);
                if !out.is_empty() && !out.ends_with('\n') {
                    out.push('\n');
                }
                capitalize_next = true;
            }
            OutputUnit::ParagraphBreak => {
                trim_trailing_spaces(&mut out);
                if !out.is_empty() {
                    while out.ends_with('\n') {
                        out.pop();
                    }
                    out.push_str("\n\n");
                }
                capitalize_next = true;
            }
        }
    }

    out
}

fn trim_trailing_spaces(out: &mut String) {
    while out.ends_with(' ') {
        out.pop();
    }
}

fn capitalize_first(word: &str) -> String {
    let mut chars = word.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

fn finish_sentence(mut text: String) -> String {
    trim_trailing_spaces(&mut text);
    if text.is_empty() || text.ends_with(['.', '!', '?', '\n']) {
        text
    } else {
        text.push('.');
        text
    }
}

/// Verify the ADR-0026 zero-hallucination post-condition: every lexical word in
/// `cleaned_output` must appear as a strict ordered subsequence of `raw_input`.
///
/// Rejects any invented word, word substitution, word reordering, or duplicate
/// expansion with [`SubsetViolation`].
pub fn enforce_subset_invariant(
    raw_input: &str,
    cleaned_output: &str,
) -> Result<(), SubsetViolation> {
    let raw_words = raw_input
        .split_whitespace()
        .filter_map(lexical_fold)
        .collect::<Vec<_>>();

    let mut raw_cursor = 0_usize;
    for (out_idx, out_piece) in cleaned_output.split_whitespace().enumerate() {
        let Some(out_folded) = lexical_fold(out_piece) else {
            continue;
        };
        let mut matched = false;
        while raw_cursor < raw_words.len() {
            let candidate_match = raw_words[raw_cursor] == out_folded;
            raw_cursor += 1;
            if candidate_match {
                matched = true;
                break;
            }
        }
        if !matched {
            let display = out_piece.trim_matches(|ch: char| !ch.is_alphanumeric() && ch != '\'');
            return Err(SubsetViolation {
                offending_word: display.to_string(),
                output_index: out_idx,
            });
        }
    }
    Ok(())
}

fn lexical_fold(piece: &str) -> Option<String> {
    let trimmed = piece.trim_matches(|ch: char| !ch.is_alphanumeric() && ch != '\'');
    if trimmed.is_empty() {
        return None;
    }
    // Fold the initial scalar through uppercase -> lowercase so Unicode 1-to-N
    // titlecase expansions (e.g. 'ß' -> "SS") compare equal after sentence-start
    // capitalization.
    let mut chars = trimmed.chars();
    let first = chars.next()?;
    let mut folded = first
        .to_uppercase()
        .flat_map(char::to_lowercase)
        .collect::<String>();
    folded.extend(chars.flat_map(char::to_lowercase));
    Some(folded)
}

/// End-to-end `SpanCrf` cleanup pipeline with deterministic fallback and
/// non-bypassable lexical subset verification.
pub struct SpanCrfPipeline {
    primary: Arc<dyn SpanTagger>,
    fallback: DeterministicSpanTagger,
}

impl Default for SpanCrfPipeline {
    fn default() -> Self {
        Self::default_light()
    }
}

impl SpanCrfPipeline {
    pub fn default_light() -> Self {
        Self {
            primary: Arc::new(DeterministicSpanTagger),
            fallback: DeterministicSpanTagger,
        }
    }

    pub fn with_primary(primary: Arc<dyn SpanTagger>) -> Self {
        Self {
            primary,
            fallback: DeterministicSpanTagger,
        }
    }

    /// Run the configured primary [`SpanTagger`] and enforce the zero-hallucination
    /// lexical subset gate without falling back, surfacing any error directly.
    pub fn clean_checked(&self, raw: &str) -> Result<String, SpanCrfError> {
        let tokens = tokenize_source(raw);
        let tags = self.primary.tag(&tokens)?;
        let rendered = render_tagged_tokens(&tokens, &tags)?;
        enforce_subset_invariant(raw, &rendered)?;
        Ok(rendered)
    }

    /// Production `Light` cleanup entry point: runs primary tagger + subset gate,
    /// falling back to [`DeterministicSpanTagger`] (and raw text as an ultimate
    /// fail-safe) so injection is never blocked and never hallucinates.
    pub fn clean(&self, raw: &str) -> String {
        if let Ok(cleaned) = self.clean_checked(raw) {
            return cleaned;
        }
        let tokens = tokenize_source(raw);
        if let Ok(tags) = self.fallback.tag(&tokens) {
            if let Ok(rendered) = render_tagged_tokens(&tokens, &tags) {
                if enforce_subset_invariant(raw, &rendered).is_ok() {
                    return rendered;
                }
            }
        }
        raw.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn deterministic_span_tagger_strips_fillers_stutters_and_formats_punctuation() {
        let pipeline = SpanCrfPipeline::default_light();
        let out = pipeline.clean("um send send the build comma you know then ship it period");
        assert_eq!(out, "Send the build, then ship it.");
    }

    #[test]
    fn deterministic_span_tagger_retracts_self_correction_repairs() {
        let pipeline = SpanCrfPipeline::default_light();
        assert_eq!(
            pipeline.clean("schedule it for Tuesday no wait Friday"),
            "Schedule it for Friday."
        );
        assert_eq!(
            pipeline.clean("route traffic to staging sorry i meant production"),
            "Route traffic to production."
        );
        assert_eq!(
            pipeline.clean("deploy staging period wrong branch scratch that ship main"),
            "Deploy staging. Ship main."
        );
    }

    #[test]
    fn deterministic_span_tagger_formats_lines_and_paragraphs() {
        let pipeline = SpanCrfPipeline::default_light();
        assert_eq!(
            pipeline.clean("first line new line second line"),
            "First line\nSecond line."
        );
        assert_eq!(
            pipeline.clean("hello world question mark new paragraph next section"),
            "Hello world?\n\nNext section."
        );
    }

    #[test]
    fn subset_invariant_rejects_invented_substituted_reordered_and_overduplicated_words() {
        let raw = "um schedule it for Tuesday no wait Friday";

        // Valid subset passes.
        assert!(enforce_subset_invariant(raw, "Schedule it for Friday.").is_ok());

        // Invented word ("please") rejected.
        assert_eq!(
            enforce_subset_invariant(raw, "Schedule it for Friday please."),
            Err(SubsetViolation {
                offending_word: "please".to_string(),
                output_index: 4,
            })
        );

        // Substituted word ("Monday") rejected.
        assert_eq!(
            enforce_subset_invariant(raw, "Schedule it for Monday."),
            Err(SubsetViolation {
                offending_word: "Monday".to_string(),
                output_index: 3,
            })
        );

        // Reordered words ("Friday for") rejected.
        assert_eq!(
            enforce_subset_invariant(raw, "Schedule it Friday for."),
            Err(SubsetViolation {
                offending_word: "for".to_string(),
                output_index: 3,
            })
        );

        // Over-duplicated word ("Friday Friday") rejected when "Friday" appeared once.
        assert_eq!(
            enforce_subset_invariant(raw, "Schedule it for Friday Friday."),
            Err(SubsetViolation {
                offending_word: "Friday".to_string(),
                output_index: 4,
            })
        );
    }

    #[test]
    fn viterbi_decode_selects_globally_optimal_tag_sequence_and_rejects_nan() {
        let transitions = default_crf_transitions();
        let mut e0 = [-3.0_f32; NUM_SPAN_TAGS];
        e0[SpanTag::DropFiller.as_index()] = 4.0; // "um"

        let mut e1 = [-3.0_f32; NUM_SPAN_TAGS];
        e1[SpanTag::Keep.as_index()] = 4.5; // "ship"

        // Ambiguous consecutive punctuation emissions where PunctComma + PunctPeriod
        // gets penalized (-2.5) so Viterbi prefers DropFiller on the second slot.
        let mut e2 = [-3.0_f32; NUM_SPAN_TAGS];
        e2[SpanTag::PunctPeriod.as_index()] = 3.0;

        let mut e3 = [-3.0_f32; NUM_SPAN_TAGS];
        e3[SpanTag::PunctComma.as_index()] = 2.0;
        e3[SpanTag::DropFiller.as_index()] = 0.8;

        let tags = viterbi_decode(&[e0, e1, e2, e3], &transitions).unwrap();
        assert_eq!(
            tags,
            vec![
                SpanTag::DropFiller,
                SpanTag::Keep,
                SpanTag::PunctPeriod,
                SpanTag::DropFiller,
            ]
        );

        // Non-finite emission score must return a typed error, never panic.
        let mut bad = e0;
        bad[0] = f32::NAN;
        assert_eq!(
            viterbi_decode(&[bad], &transitions),
            Err(SpanCrfError::NonFiniteScore {
                token_index: 0,
                tag_index: 0,
            })
        );
    }

    struct FailingTagger;

    impl SpanTagger for FailingTagger {
        fn name(&self) -> &'static str {
            "failing-mock-tagger"
        }

        fn tag(&self, _tokens: &[SourceToken]) -> Result<Vec<SpanTag>, SpanCrfError> {
            Err(SpanCrfError::BackendUnavailable(
                "onnx session uninitialized".to_string(),
            ))
        }
    }

    #[test]
    fn pipeline_falls_back_to_deterministic_tagger_when_primary_backend_fails() {
        let pipeline = SpanCrfPipeline::with_primary(Arc::new(FailingTagger));
        assert!(pipeline.clean_checked("um ship it period").is_err());
        assert_eq!(pipeline.clean("um ship it period"), "Ship it.");
    }

    #[test]
    fn span_crf_light_cleanup_completes_well_under_50ms_cpu_budget_on_long_dictation() {
        let clause =
            "um ship ship the Kaydence engine comma you know for Tuesday no wait Friday period";
        let messy_passage = vec![clause; 25].join(" "); // 375 tokens
        let pipeline = SpanCrfPipeline::default_light();

        let started = Instant::now();
        let cleaned = pipeline.clean(&messy_passage);
        let elapsed = started.elapsed();

        assert!(
            elapsed.as_millis() < u128::from(SPAN_CRF_CPU_BUDGET_MS),
            "SpanCrf took {} ms, exceeding {} ms CPU budget",
            elapsed.as_millis(),
            SPAN_CRF_CPU_BUDGET_MS
        );
        assert!(cleaned.starts_with("Ship the Kaydence engine, for Friday."));
        assert!(enforce_subset_invariant(&messy_passage, &cleaned).is_ok());
    }
}
