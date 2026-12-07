//! Personal Lexicon (D4, ADR-0027 §5) — strictly text-only vocabulary,
//! replacements, and snippets.
//!
//! Architectural biometric boundary:
//! - Stores ONLY UTF-8 text pairs (`spoken` -> `replacement`) and categories.
//! - Zero acoustic embeddings, zero MFCCs/spectrograms, zero speaker-verification
//!   vectors. Exempt from BIPA / GDPR Art. 9 / CCPA biometric classification by
//!   construction.
//! - Backward-compatible serde aliases accept legacy `"voiceprint"` JSON keys on
//!   read while always serializing `"personal_lexicon"`.

use crate::dictionary::{DictionaryPass, DictionaryTerm, Snippet};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use ulid::Ulid;

pub const LEXICON_FILE_NAME: &str = "personal-lexicon.json";
pub const LEXICON_SCHEMA_VERSION: u16 = 1;
pub const MAX_ENTRIES: usize = 2_048;
pub const MAX_FIELD_CHARS: usize = 512;

#[derive(Debug, thiserror::Error)]
pub enum LexiconError {
    #[error("personal lexicon io: {0}")]
    Io(#[from] io::Error),
    #[error("personal lexicon json: {0}")]
    Json(#[from] serde_json::Error),
    #[error("spoken phrase cannot be empty")]
    EmptySpoken,
    #[error("replacement text cannot be empty")]
    EmptyReplacement,
    #[error("lexicon field exceeds {MAX_FIELD_CHARS} characters")]
    FieldTooLong,
    #[error("personal lexicon reached maximum capacity ({MAX_ENTRIES} entries)")]
    CapacityReached,
    #[error("lexicon entry not found: {0}")]
    NotFound(String),
}

/// Wire DTO shared with the Tauri React frontend (`#[serde(rename_all = "camelCase")]`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LexiconEntryDto {
    pub id: String,
    pub spoken: String,
    pub replacement: String,
    pub category: String,
    pub updated_at: u64,
    pub updated_at_ms: u64,
    pub biometric_free: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct PersistedLexiconFile {
    #[serde(default = "default_schema_version")]
    schema_version: u16,
    #[serde(default, alias = "voiceprint", alias = "entries")]
    personal_lexicon: Vec<PersistedLexiconEntry>,
}

const fn default_schema_version() -> u16 {
    LEXICON_SCHEMA_VERSION
}

impl Default for PersistedLexiconFile {
    fn default() -> Self {
        Self {
            schema_version: LEXICON_SCHEMA_VERSION,
            personal_lexicon: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct PersistedLexiconEntry {
    id: String,
    spoken: String,
    replacement: String,
    #[serde(default = "default_category")]
    category: String,
    #[serde(default)]
    updated_at_ms: u64,
}

fn default_category() -> String {
    "term".to_string()
}

impl From<&PersistedLexiconEntry> for LexiconEntryDto {
    fn from(entry: &PersistedLexiconEntry) -> Self {
        Self {
            id: entry.id.clone(),
            spoken: entry.spoken.clone(),
            replacement: entry.replacement.clone(),
            category: entry.category.clone(),
            updated_at: entry.updated_at_ms,
            updated_at_ms: entry.updated_at_ms,
            biometric_free: true,
        }
    }
}

#[derive(Debug, Clone)]
pub struct PersonalLexiconStore {
    path: PathBuf,
}

impl PersonalLexiconStore {
    pub fn new(app_data_dir: impl AsRef<Path>) -> Self {
        Self {
            path: app_data_dir.as_ref().join(LEXICON_FILE_NAME),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn list(&self) -> Result<Vec<LexiconEntryDto>, LexiconError> {
        let mut entries = self
            .load_file()?
            .personal_lexicon
            .iter()
            .map(LexiconEntryDto::from)
            .collect::<Vec<_>>();
        entries.sort_by(|a, b| {
            b.updated_at_ms
                .cmp(&a.updated_at_ms)
                .then_with(|| a.spoken.cmp(&b.spoken))
        });
        Ok(entries)
    }

    pub fn upsert(
        &self,
        spoken: &str,
        replacement: &str,
        category: Option<&str>,
    ) -> Result<LexiconEntryDto, LexiconError> {
        let spoken = sanitize_text_field(spoken);
        let replacement = sanitize_text_field(replacement);
        if spoken.is_empty() {
            return Err(LexiconError::EmptySpoken);
        }
        if replacement.is_empty() {
            return Err(LexiconError::EmptyReplacement);
        }
        if spoken.chars().count() > MAX_FIELD_CHARS || replacement.chars().count() > MAX_FIELD_CHARS
        {
            return Err(LexiconError::FieldTooLong);
        }
        let normalized_category = normalize_category(category);
        let now_ms = current_unix_ms();

        let mut file = self.load_file()?;
        if let Some(existing) = file
            .personal_lexicon
            .iter_mut()
            .find(|e| e.spoken.eq_ignore_ascii_case(&spoken))
        {
            existing.spoken = spoken;
            existing.replacement = replacement;
            existing.category = normalized_category;
            existing.updated_at_ms = now_ms;
            let dto = LexiconEntryDto::from(&*existing);
            self.save_file(&file)?;
            return Ok(dto);
        }

        if file.personal_lexicon.len() >= MAX_ENTRIES {
            return Err(LexiconError::CapacityReached);
        }

        let created = PersistedLexiconEntry {
            id: Ulid::new().to_string(),
            spoken,
            replacement,
            category: normalized_category,
            updated_at_ms: now_ms,
        };
        let dto = LexiconEntryDto::from(&created);
        file.personal_lexicon.push(created);
        self.save_file(&file)?;
        Ok(dto)
    }

    pub fn delete(&self, id: &str) -> Result<(), LexiconError> {
        let trimmed = id.trim();
        if trimmed.is_empty() {
            return Err(LexiconError::NotFound(String::new()));
        }
        let mut file = self.load_file()?;
        let before = file.personal_lexicon.len();
        file.personal_lexicon.retain(|entry| entry.id != trimmed);
        if file.personal_lexicon.len() == before {
            return Err(LexiconError::NotFound(trimmed.to_string()));
        }
        self.save_file(&file)
    }

    /// Build a deterministic `DictionaryPass` for the live transcription pipeline.
    pub fn to_dictionary_pass(&self) -> Result<DictionaryPass, LexiconError> {
        let file = self.load_file()?;
        let mut terms = Vec::new();
        let mut snippets = Vec::new();
        for entry in &file.personal_lexicon {
            if entry.category == "snippet" {
                snippets.push(Snippet::exact(&entry.spoken, &entry.replacement));
            } else {
                let mut term = DictionaryTerm::user(&entry.spoken, &entry.replacement);
                if entry.category == "case_sensitive" || entry.category == "acronym" {
                    term = term.case_sensitive();
                }
                terms.push(term);
            }
        }
        Ok(DictionaryPass::new()
            .with_terms(terms)
            .with_snippets(snippets))
    }

    fn load_file(&self) -> Result<PersistedLexiconFile, LexiconError> {
        match fs::read_to_string(&self.path) {
            Ok(raw) => Ok(serde_json::from_str(&raw)?),
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                Ok(PersistedLexiconFile::default())
            }
            Err(err) => Err(LexiconError::Io(err)),
        }
    }

    fn save_file(&self, file: &PersistedLexiconFile) -> Result<(), LexiconError> {
        let json = serde_json::to_string_pretty(file)?;
        crate::privacy_fs::write_private_file(&self.path, json.as_bytes())?;
        Ok(())
    }
}

fn sanitize_text_field(input: &str) -> String {
    input
        .chars()
        .filter(|ch| !ch.is_control() || *ch == '\n' || *ch == '\t')
        .collect::<String>()
        .trim()
        .to_string()
}

fn normalize_category(category: Option<&str>) -> String {
    let cleaned = sanitize_text_field(category.unwrap_or(""));
    if cleaned.is_empty() {
        return "term".to_string();
    }
    match cleaned.to_ascii_lowercase().as_str() {
        "snippet" => "snippet".to_string(),
        "acronym" | "case_sensitive" => "acronym".to_string(),
        _ => cleaned.chars().take(48).collect(),
    }
}

fn current_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(u128::from(u64::MAX)) as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "kaydence-lexicon-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn lexicon_crud_and_dictionary_pass_remain_pure_text() {
        let dir = temp_dir("crud");
        let store = PersonalLexiconStore::new(&dir);
        assert!(store.list().unwrap().is_empty());

        let created = store.upsert("cadence", "Kaydence", Some("name")).unwrap();
        assert_eq!(created.spoken, "cadence");
        assert_eq!(created.replacement, "Kaydence");
        assert_eq!(created.category, "name");
        assert!(created.biometric_free);

        // Case-insensitive upsert updates existing entry in place.
        let updated = store
            .upsert("Cadence", "Kaydence App", Some("term"))
            .unwrap();
        assert_eq!(updated.id, created.id);
        assert_eq!(store.list().unwrap().len(), 1);

        let pass = store.to_dictionary_pass().unwrap();
        assert_eq!(pass.apply_text("hello cadence"), "hello Kaydence App");

        store.delete(&created.id).unwrap();
        assert!(store.list().unwrap().is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_voiceprint_key_deserializes_cleanly() {
        let dir = temp_dir("alias");
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join(LEXICON_FILE_NAME),
            r#"{"schema_version":1,"voiceprint":[{"id":"01J0","spoken":"idc","replacement":"Island Dev Crew"}]}"#,
        )
        .unwrap();

        let store = PersonalLexiconStore::new(&dir);
        let items = store.list().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].replacement, "Island Dev Crew");
        assert!(items[0].biometric_free);
        let _ = fs::remove_dir_all(&dir);
    }
}
