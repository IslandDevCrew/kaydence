//! Conductor 4-Tier Risk Gate, Hard-Forbidden Policy, Anti-DNS-Rebinding MCP
//! Validator, and Tamper-Evident SHA-256 Hash-Chained Audit Log (ADR-0027).
//!
//! Security invariants:
//! 1. **Zero Voice Confirm (`voiceConfirmAllowed = false` always)**: Spoken audio
//!    can NEVER approve or execute a mutating action.
//! 2. **Unicode BiDi & ANSI Sanitization**: Strips Trojan-Source BiDi overrides
//!    (`U+202A..U+202E`, `U+2066..U+2069`, `U+061C`, `U+200E`, `U+200F`) and ANSI
//!    CSI/OSC escapes before classification, display, and SHA-256 hashing.
//! 3. **Hard-Forbidden Rust Policy**: Disk wipes, fork bombs, `curl|sh` pipes,
//!    SSH/keychain credential exfiltration, and tampering with Kaydence's own
//!    audit log or security policy return `tier = "forbidden"` (`blocked = true`).
//! 4. **Anti-Clickjacking Timing**: Mutating tiers (`tier1..tier3`) enforce a
//!    `500 ms` arming delay; `tier3_destructive` requires an `800 ms` physical
//!    hold-to-confirm gesture decoupled from the dictation PTT key.
//! 5. **Hash-Chained Local Audit (`conductor-audit.jsonl`)**: Append-only `0600`
//!    log where `entryHash = SHA256(seq || timestampMs || proposalId ||
//!    canonicalHash || tier || approved || summary || prevHash)`.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use ulid::Ulid;

pub const AUDIT_LOG_FILE_NAME: &str = "conductor-audit.jsonl";
pub const GENESIS_PREV_HASH: &str =
    "0000000000000000000000000000000000000000000000000000000000000000";
pub const ARMING_DELAY_MS: u64 = 500;
pub const TIER3_HOLD_DURATION_MS: u64 = 800;

#[derive(Debug, thiserror::Error)]
pub enum ConductorError {
    #[error("conductor io: {0}")]
    Io(#[from] io::Error),
    #[error("conductor json: {0}")]
    Json(#[from] serde_json::Error),
    #[error("proposal command cannot be empty")]
    EmptyCommand,
    #[error("proposal id cannot be empty")]
    EmptyProposalId,
    #[error("invalid canonical SHA-256 hash")]
    InvalidCanonicalHash,
    #[error("hard-forbidden proposals cannot be approved through the confirm gate")]
    ForbiddenApprovalBlocked,
    #[error("audit log hash chain broken at sequence {seq}")]
    AuditChainTampered { seq: u64 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RiskTier {
    #[serde(rename = "tier0_read")]
    Tier0Read,
    #[serde(rename = "tier1_reversible")]
    Tier1Reversible,
    #[serde(rename = "tier2_mutate")]
    Tier2Mutate,
    #[serde(rename = "tier3_destructive")]
    Tier3Destructive,
    #[serde(rename = "forbidden")]
    Forbidden,
}

impl RiskTier {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Tier0Read => "tier0_read",
            Self::Tier1Reversible => "tier1_reversible",
            Self::Tier2Mutate => "tier2_mutate",
            Self::Tier3Destructive => "tier3_destructive",
            Self::Forbidden => "forbidden",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Tier0Read => "Tier 0 · Read-Only Inspection",
            Self::Tier1Reversible => "Tier 1 · Reversible Local Workspace Edit",
            Self::Tier2Mutate => "Tier 2 · Process / State Mutation",
            Self::Tier3Destructive => "Tier 3 · External / Destructive / Remote Fleet",
            Self::Forbidden => "Hard-Forbidden · Blocked by Rust Policy",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "tier0_read" | "tier0" => Self::Tier0Read,
            "tier1_reversible" | "tier1" => Self::Tier1Reversible,
            "tier2_mutate" | "tier2" => Self::Tier2Mutate,
            "tier3_destructive" | "tier3" => Self::Tier3Destructive,
            _ => Self::Forbidden,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConductorProposalEvaluation {
    pub proposal_id: String,
    pub command_summary: String,
    pub raw_command: String,
    pub sanitized_command: String,
    pub target_host: String,
    pub tier: String,
    pub risk_label: String,
    pub rationale: String,
    pub reasons: Vec<String>,
    pub canonical_hash: String,
    pub arming_delay_ms: u64,
    pub hold_duration_ms: u64,
    pub voice_confirm_allowed: bool,
    pub blocked: bool,
    pub had_control_chars_stripped: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConductorAuditEntry {
    pub seq: u64,
    pub timestamp: String,
    pub timestamp_ms: u64,
    pub proposal_id: String,
    pub canonical_hash: String,
    pub tier: String,
    #[serde(default = "default_target_host")]
    pub target_host: String,
    pub approved: bool,
    pub summary: String,
    pub prev_hash: String,
    pub entry_hash: String,
}

fn default_target_host() -> String {
    "this-machine".to_string()
}

/// Strip Unicode BiDi Trojan-Source overrides, zero-width spoofing characters,
/// and ANSI terminal escape sequences. Returns `(sanitized, stripped_any)`.
pub fn sanitize_command_display(raw: &str) -> (String, bool) {
    let mut out = String::with_capacity(raw.len());
    let mut stripped = false;
    let mut chars = raw.chars().peekable();

    while let Some(ch) = chars.next() {
        // Strip ANSI ESC [...] or ESC ] ... BEL sequences.
        if ch == '\x1b' {
            stripped = true;
            match chars.peek().copied() {
                Some('[') => {
                    let _ = chars.next();
                    for c in chars.by_ref() {
                        if ('@'..='~').contains(&c) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    let _ = chars.next();
                    for c in chars.by_ref() {
                        if c == '\x07' {
                            break;
                        }
                    }
                }
                _ => {}
            }
            continue;
        }

        if is_bidi_or_spoof_char(ch) || (ch.is_control() && ch != '\n' && ch != '\t') {
            stripped = true;
            continue;
        }
        out.push(ch);
    }

    (out.trim().to_string(), stripped)
}

fn is_bidi_or_spoof_char(ch: char) -> bool {
    matches!(
        ch,
        '\u{061C}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{2069}'
            | '\u{FEFF}'
    )
}

/// Evaluate a proposed Conductor command into the 4-tier risk model + hard-forbidden
/// policy, computing the canonical SHA-256 binding `target_host` and `sanitized_command`.
pub fn evaluate_proposal(
    command_summary: &str,
    raw_command: &str,
    target_host: &str,
) -> Result<ConductorProposalEvaluation, ConductorError> {
    let (sanitized_command, stripped_cmd) = sanitize_command_display(raw_command);
    if sanitized_command.is_empty() {
        return Err(ConductorError::EmptyCommand);
    }
    let (clean_summary, stripped_sum) = sanitize_command_display(command_summary);
    let summary = if clean_summary.is_empty() {
        sanitized_command.chars().take(120).collect::<String>()
    } else {
        clean_summary
    };
    let (clean_host, stripped_host) = sanitize_command_display(target_host);
    let host = if clean_host.is_empty() {
        "local".to_string()
    } else {
        clean_host
    };
    let had_control_chars_stripped = stripped_cmd || stripped_sum || stripped_host;

    let (mut tier, mut reasons) = classify_command(&sanitized_command, &host);
    if had_control_chars_stripped && tier != RiskTier::Forbidden {
        reasons.push(
            "Stripped hidden Unicode BiDi / ANSI control characters before hashing".to_string(),
        );
        if matches!(tier, RiskTier::Tier0Read | RiskTier::Tier1Reversible) {
            tier = RiskTier::Tier2Mutate;
        }
    }

    let canonical_hash = compute_proposal_hash(&host, &sanitized_command, tier);
    let arming_delay_ms = match tier {
        RiskTier::Tier0Read | RiskTier::Forbidden => 0,
        RiskTier::Tier1Reversible | RiskTier::Tier2Mutate | RiskTier::Tier3Destructive => {
            ARMING_DELAY_MS
        }
    };
    let hold_duration_ms = if tier == RiskTier::Tier3Destructive {
        TIER3_HOLD_DURATION_MS
    } else {
        0
    };

    let rationale = reasons.join("; ");

    Ok(ConductorProposalEvaluation {
        proposal_id: Ulid::new().to_string(),
        command_summary: summary,
        raw_command: sanitized_command.clone(),
        sanitized_command,
        target_host: host,
        tier: tier.as_str().to_string(),
        risk_label: tier.label().to_string(),
        rationale,
        reasons,
        canonical_hash,
        arming_delay_ms,
        hold_duration_ms,
        voice_confirm_allowed: false,
        blocked: tier == RiskTier::Forbidden,
        had_control_chars_stripped,
    })
}

fn compute_proposal_hash(target_host: &str, sanitized_command: &str, tier: RiskTier) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"kaydence-conductor-proposal-v1\n");
    hasher.update(tier.as_str().as_bytes());
    hasher.update(b"\n");
    hasher.update(target_host.as_bytes());
    hasher.update(b"\n");
    hasher.update(sanitized_command.as_bytes());
    hex_lower(&hasher.finalize())
}

fn classify_command(command: &str, target_host: &str) -> (RiskTier, Vec<String>) {
    let lower = command.to_ascii_lowercase();
    let normalized = lower.split_whitespace().collect::<Vec<_>>().join(" ");

    // 1. Hard-Forbidden Rust Policy (never executable even if requested).
    let forbidden_checks: &[(&str, &str)] = &[
        (
            "rm -rf /",
            "Root filesystem wipe pattern (`rm -rf /`) is hard-forbidden",
        ),
        (
            "rm -fr /",
            "Root filesystem wipe pattern (`rm -fr /`) is hard-forbidden",
        ),
        ("mkfs", "Filesystem formatting (`mkfs`) is hard-forbidden"),
        (
            "diskutil eraseDisk",
            "Disk erasure (`diskutil eraseDisk`) is hard-forbidden",
        ),
        (
            "dd if=",
            "Raw block-device write (`dd if=`) is hard-forbidden",
        ),
        (":(){ :|:& };:", "Fork-bomb shell pattern is hard-forbidden"),
        (
            "conductor-audit.jsonl",
            "Tampering with Conductor's hash-chained audit log is hard-forbidden",
        ),
        (
            ".ssh/id_",
            "Reading or modifying private SSH identity keys is hard-forbidden",
        ),
        (
            "authorized_keys",
            "Mutating SSH `authorized_keys` via voice agent is hard-forbidden",
        ),
        (
            "security find-generic-password",
            "macOS Keychain secret extraction is hard-forbidden",
        ),
        (
            "security dump-keychain",
            "macOS Keychain dump is hard-forbidden",
        ),
        ("cmdkey /list", "Windows credential dump is hard-forbidden"),
        ("mimikatz", "Credential dumping tool is hard-forbidden"),
    ];
    for (needle, reason) in forbidden_checks {
        if normalized.contains(&needle.to_ascii_lowercase()) {
            return (RiskTier::Forbidden, vec![(*reason).to_string()]);
        }
    }

    // Remote script pipe-to-shell (`curl ... | sh` / `wget ... | bash`).
    if (normalized.contains("curl ") || normalized.contains("wget "))
        && (normalized.contains("| sh")
            || normalized.contains("|sh")
            || normalized.contains("| bash")
            || normalized.contains("|bash")
            || normalized.contains("| zsh")
            || normalized.contains("| pwsh"))
    {
        return (
            RiskTier::Forbidden,
            vec![
                "Piping remote network output into a shell interpreter is hard-forbidden"
                    .to_string(),
            ],
        );
    }

    let is_remote_host = !matches!(
        target_host.trim().to_ascii_lowercase().as_str(),
        "" | "local" | "localhost" | "this-machine"
    );

    // 2. Tier 3 — External / Destructive / Remote Fleet / Privilege Escalation.
    let mut tier3_reasons = Vec::new();
    if is_remote_host {
        tier3_reasons.push(format!(
            "Targets remote fleet host '{target_host}' across machine boundary"
        ));
    }
    for (needle, reason) in [
        ("git push", "Pushes commits to a remote repository"),
        ("gh pr merge", "Merges a pull request on remote GitHub"),
        (
            "rm -rf ",
            "Recursive force deletion cannot be trivially undone",
        ),
        ("rm -r ", "Recursive directory removal"),
        (
            "git reset --hard",
            "Discards uncommitted working-tree changes",
        ),
        ("git clean -fd", "Deletes untracked workspace files"),
        ("sudo ", "Requests elevated superuser privileges"),
        ("ssh ", "Opens remote SSH execution channel"),
        ("scp ", "Transfers files over remote SSH"),
        ("rsync ", "Synchronizes files across paths or hosts"),
        ("tailscale ", "Modifies or queries Tailnet mesh daemon"),
        ("launchctl ", "Controls macOS launchd services"),
        ("systemctl ", "Controls Linux systemd services"),
        ("publish", "Publishes artifacts externally"),
        ("deploy", "Triggers deployment action"),
    ] {
        if normalized.contains(needle) {
            tier3_reasons.push(reason.to_string());
        }
    }
    if !tier3_reasons.is_empty() {
        return (RiskTier::Tier3Destructive, tier3_reasons);
    }

    // 3. Tier 0 — Pure Read-Only Inspection (only when zero shell chaining / redirection).
    let has_shell_chaining = command.contains('|')
        || command.contains(';')
        || command.contains("&&")
        || command.contains("||")
        || command.contains('>')
        || command.contains('<')
        || command.contains("$(")
        || command.contains('`');

    let read_only_prefixes = [
        "git status",
        "git diff",
        "git log",
        "git show",
        "git branch --show-current",
        "ls",
        "pwd",
        "cat ",
        "rg ",
        "cargo check",
        "cargo test --no-run",
    ];
    if !has_shell_chaining
        && read_only_prefixes
            .iter()
            .any(|prefix| normalized == *prefix || normalized.starts_with(&format!("{prefix} ")))
    {
        return (
            RiskTier::Tier0Read,
            vec!["Read-only local workspace inspection with no shell chaining".to_string()],
        );
    }

    // 4. Tier 1 — Reversible Local Workspace Edit / Format / Test.
    let tier1_prefixes = [
        "git add ",
        "git checkout -b ",
        "git switch -c ",
        "git stash",
        "cargo fmt",
        "cargo clippy",
        "cargo test",
        "pnpm test",
        "pnpm run typecheck",
    ];
    if !has_shell_chaining
        && tier1_prefixes
            .iter()
            .any(|prefix| normalized == prefix.trim() || normalized.starts_with(prefix))
    {
        return (
            RiskTier::Tier1Reversible,
            vec!["Reversible local workspace verification or staging action".to_string()],
        );
    }

    // 5. Default fail-safe: Tier 2 Mutation.
    let mut reasons = vec!["Local process execution or workspace state mutation".to_string()];
    if has_shell_chaining {
        reasons.push("Contains shell pipeline, redirection, or compound operator".to_string());
    }
    (RiskTier::Tier2Mutate, reasons)
}

/// 5-check anti-DNS-rebinding & CSRF validator for optional `127.0.0.1` local
/// MCP loopback requests (ADR-0027 §2). Pure so unit tests exercise every rule
/// without opening a socket.
#[derive(Debug, Clone)]
pub struct LoopbackMcpHeaders<'a> {
    pub method: &'a str,
    pub host: Option<&'a str>,
    pub origin: Option<&'a str>,
    pub sec_fetch_site: Option<&'a str>,
    pub content_type: Option<&'a str>,
    pub bearer_token: Option<&'a str>,
}

pub fn validate_loopback_mcp_request(
    headers: &LoopbackMcpHeaders<'_>,
    expected_port: u16,
    expected_session_token: &str,
) -> Result<(), &'static str> {
    if expected_session_token.len() < 32 {
        return Err("server capability token uninitialized");
    }

    // Check 1: Strict Host header match (blocks DNS rebinding like evil.attacker.com -> 127.0.0.1).
    let expected_host_v4 = format!("127.0.0.1:{expected_port}");
    let expected_host_v6 = format!("[::1]:{expected_port}");
    let Some(host) = headers.host.map(str::trim) else {
        return Err("missing Host header");
    };
    if host != expected_host_v4 && host != expected_host_v6 {
        return Err("Host header failed loopback anti-DNS-rebinding check");
    }

    // Check 2: Origin header check (browser requests always attach Origin; reject any web origin).
    if let Some(origin) = headers.origin.map(str::trim) {
        if !origin.is_empty() && origin != "tauri://localhost" {
            return Err("untrusted Origin header rejected");
        }
    }

    // Check 3: Sec-Fetch-Site check (blocks cross-site browser fetch/XHR).
    if let Some(site) = headers.sec_fetch_site.map(str::trim) {
        if site.eq_ignore_ascii_case("cross-site") {
            return Err("cross-site browser request rejected");
        }
    }

    // Check 4: Non-simple Content-Type required on POST (triggers CORS preflight in browsers).
    if headers.method.eq_ignore_ascii_case("POST") {
        let ok_ct = headers
            .content_type
            .map(str::trim)
            .is_some_and(|ct| ct.starts_with("application/json"));
        if !ok_ct {
            return Err("POST requires application/json Content-Type");
        }
    } else {
        return Err("only POST is permitted on loopback MCP");
    }

    // Check 5: Constant-time 256-bit per-session capability token check.
    let Some(presented) = headers.bearer_token.map(str::trim) else {
        return Err("missing per-session capability token");
    };
    if !constant_time_eq(presented.as_bytes(), expected_session_token.as_bytes()) {
        return Err("invalid per-session capability token");
    }

    Ok(())
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0_u8;
    for (&lhs, &rhs) in a.iter().zip(b.iter()) {
        diff |= lhs ^ rhs;
    }
    diff == 0
}

#[derive(Debug, Clone)]
pub struct ConductorAuditStore {
    path: PathBuf,
}

impl ConductorAuditStore {
    pub fn new(app_data_dir: impl AsRef<Path>) -> Self {
        Self {
            path: app_data_dir.as_ref().join(AUDIT_LOG_FILE_NAME),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn list(&self) -> Result<Vec<ConductorAuditEntry>, ConductorError> {
        let entries = self.read_and_verify_all()?;
        Ok(entries)
    }

    pub fn record_decision(
        &self,
        proposal_id: &str,
        canonical_hash: &str,
        tier_raw: &str,
        approved: bool,
        summary: Option<&str>,
        target_host: Option<&str>,
    ) -> Result<ConductorAuditEntry, ConductorError> {
        let proposal_id = proposal_id.trim();
        if proposal_id.is_empty() {
            return Err(ConductorError::EmptyProposalId);
        }
        let canonical_hash = canonical_hash.trim().to_ascii_lowercase();
        if canonical_hash.len() != 64 || !canonical_hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(ConductorError::InvalidCanonicalHash);
        }
        let tier = RiskTier::parse(tier_raw);
        if tier == RiskTier::Forbidden && approved {
            return Err(ConductorError::ForbiddenApprovalBlocked);
        }

        let existing = self.read_and_verify_all()?;
        let (seq, prev_hash) = match existing.last() {
            Some(last) => (last.seq.saturating_add(1), last.entry_hash.clone()),
            None => (1, GENESIS_PREV_HASH.to_string()),
        };
        let timestamp_ms = current_unix_ms();
        let timestamp = format_utc_hhmmss(timestamp_ms);
        let (clean_summary, _) = sanitize_command_display(summary.unwrap_or(""));
        let (clean_host, _) = sanitize_command_display(target_host.unwrap_or("this-machine"));
        let host = if clean_host.is_empty() {
            "this-machine".to_string()
        } else {
            clean_host
        };

        let entry_hash = compute_audit_entry_hash(
            seq,
            timestamp_ms,
            proposal_id,
            &canonical_hash,
            tier.as_str(),
            approved,
            &clean_summary,
            &prev_hash,
        );

        let entry = ConductorAuditEntry {
            seq,
            timestamp,
            timestamp_ms,
            proposal_id: proposal_id.to_string(),
            canonical_hash,
            tier: tier.as_str().to_string(),
            target_host: host,
            approved,
            summary: clean_summary,
            prev_hash,
            entry_hash,
        };

        let mut line = serde_json::to_string(&entry)?;
        line.push('\n');
        let mut file = crate::privacy_fs::open_private_append(&self.path)?;
        file.write_all(line.as_bytes())?;
        file.sync_data()?;
        Ok(entry)
    }

    pub fn read_and_verify_all(&self) -> Result<Vec<ConductorAuditEntry>, ConductorError> {
        let file = match fs::File::open(&self.path) {
            Ok(file) => file,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => return Err(ConductorError::Io(err)),
        };

        let reader = BufReader::new(file);
        let mut entries = Vec::new();
        let mut expected_seq = 1_u64;
        let mut expected_prev = GENESIS_PREV_HASH.to_string();

        for line in reader.lines() {
            let line = line?;
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let entry: ConductorAuditEntry = serde_json::from_str(trimmed)?;
            let recomputed = compute_audit_entry_hash(
                entry.seq,
                entry.timestamp_ms,
                &entry.proposal_id,
                &entry.canonical_hash,
                &entry.tier,
                entry.approved,
                &entry.summary,
                &entry.prev_hash,
            );
            if entry.seq != expected_seq
                || entry.prev_hash != expected_prev
                || entry.entry_hash != recomputed
            {
                return Err(ConductorError::AuditChainTampered { seq: expected_seq });
            }
            expected_seq = expected_seq.saturating_add(1);
            expected_prev = entry.entry_hash.clone();
            entries.push(entry);
        }

        Ok(entries)
    }
}

#[allow(clippy::too_many_arguments)]
fn compute_audit_entry_hash(
    seq: u64,
    timestamp_ms: u64,
    proposal_id: &str,
    canonical_hash: &str,
    tier: &str,
    approved: bool,
    summary: &str,
    prev_hash: &str,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"kaydence-conductor-audit-v1\n");
    hasher.update(seq.to_string().as_bytes());
    hasher.update(b"|");
    hasher.update(timestamp_ms.to_string().as_bytes());
    hasher.update(b"|");
    hasher.update(proposal_id.as_bytes());
    hasher.update(b"|");
    hasher.update(canonical_hash.as_bytes());
    hasher.update(b"|");
    hasher.update(tier.as_bytes());
    hasher.update(b"|");
    hasher.update(if approved { b"1" } else { b"0" });
    hasher.update(b"|");
    hasher.update(summary.as_bytes());
    hasher.update(b"|");
    hasher.update(prev_hash.as_bytes());
    hex_lower(&hasher.finalize())
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

fn format_utc_hhmmss(unix_ms: u64) -> String {
    let total_secs = unix_ms / 1_000;
    let secs_of_day = total_secs % 86_400;
    let hours = secs_of_day / 3_600;
    let mins = (secs_of_day % 3_600) / 60;
    let secs = secs_of_day % 60;
    format!("{hours:02}:{mins:02}:{secs:02}Z")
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
            "kaydence-conductor-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn four_tier_classifier_and_hard_forbidden_policy_enforce_adr_0027() {
        let t0 = evaluate_proposal("Check status", "git status", "local").unwrap();
        assert_eq!(t0.tier, "tier0_read");
        assert_eq!(t0.arming_delay_ms, 0);
        assert_eq!(t0.hold_duration_ms, 0);
        assert!(!t0.voice_confirm_allowed);
        assert!(!t0.blocked);

        let t1 = evaluate_proposal("Run unit tests", "cargo test --lib", "local").unwrap();
        assert_eq!(t1.tier, "tier1_reversible");
        assert_eq!(t1.arming_delay_ms, 500);
        assert_eq!(t1.hold_duration_ms, 0);
        assert!(!t1.voice_confirm_allowed);

        let t3 = evaluate_proposal("Push branch", "git push origin feature/x", "local").unwrap();
        assert_eq!(t3.tier, "tier3_destructive");
        assert_eq!(t3.arming_delay_ms, 500);
        assert_eq!(t3.hold_duration_ms, 800);
        assert!(!t3.voice_confirm_allowed);

        let remote = evaluate_proposal("Check remote", "git status", "omarchy-dell").unwrap();
        assert_eq!(remote.tier, "tier3_destructive");
        assert_eq!(remote.hold_duration_ms, 800);

        let forbidden = evaluate_proposal("Wipe", "rm -rf /", "local").unwrap();
        assert_eq!(forbidden.tier, "forbidden");
        assert!(forbidden.blocked);
        assert!(!forbidden.voice_confirm_allowed);

        let key_exfil =
            evaluate_proposal("Read SSH key", "cat ~/.ssh/id_ed25519", "local").unwrap();
        assert_eq!(key_exfil.tier, "forbidden");
        assert!(key_exfil.blocked);
    }

    #[test]
    fn bidi_and_ansi_spoofing_are_stripped_and_escalated() {
        let spoofed = "git status \u{202E}evil\x1b[31m";
        let eval = evaluate_proposal("Spoof check", spoofed, "local").unwrap();
        assert!(eval.had_control_chars_stripped);
        assert!(!eval.sanitized_command.contains('\u{202E}'));
        assert!(!eval.sanitized_command.contains('\x1b'));
        assert_eq!(eval.tier, "tier2_mutate");
    }

    #[test]
    fn audit_log_forms_tamper_evident_hash_chain() {
        let dir = temp_dir("audit");
        let store = ConductorAuditStore::new(&dir);
        let eval1 = evaluate_proposal("Run clippy", "cargo clippy", "local").unwrap();
        let eval2 = evaluate_proposal("Push branch", "git push origin main", "local").unwrap();

        let e1 = store
            .record_decision(
                &eval1.proposal_id,
                &eval1.canonical_hash,
                &eval1.tier,
                true,
                Some(&eval1.command_summary),
                Some("this-machine"),
            )
            .unwrap();
        let e2 = store
            .record_decision(
                &eval2.proposal_id,
                &eval2.canonical_hash,
                &eval2.tier,
                false,
                Some(&eval2.command_summary),
                Some("linux-box"),
            )
            .unwrap();

        assert_eq!(e1.seq, 1);
        assert_eq!(e1.prev_hash, GENESIS_PREV_HASH);
        assert_eq!(e2.seq, 2);
        assert_eq!(e2.prev_hash, e1.entry_hash);
        assert_eq!(store.list().unwrap().len(), 2);

        // Forbidden proposals cannot be approved even if a compromised UI tries.
        let forbidden = evaluate_proposal("Wipe", "rm -rf /", "local").unwrap();
        assert!(matches!(
            store.record_decision(
                &forbidden.proposal_id,
                &forbidden.canonical_hash,
                "forbidden",
                true,
                None,
                None,
            ),
            Err(ConductorError::ForbiddenApprovalBlocked)
        ));

        // Tampering with line 1 breaks chain verification at seq 1.
        let tampered = fs::read_to_string(store.path())
            .unwrap()
            .replace("\"approved\":false", "\"approved\":true");
        fs::write(store.path(), tampered).unwrap();
        assert!(matches!(
            store.list(),
            Err(ConductorError::AuditChainTampered { seq: 2 })
        ));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn loopback_mcp_validator_blocks_dns_rebinding_and_web_origins() {
        let token = "a".repeat(64);
        let valid = LoopbackMcpHeaders {
            method: "POST",
            host: Some("127.0.0.1:43119"),
            origin: None,
            sec_fetch_site: None,
            content_type: Some("application/json"),
            bearer_token: Some(&token),
        };
        assert!(validate_loopback_mcp_request(&valid, 43119, &token).is_ok());

        let dns_rebind = LoopbackMcpHeaders {
            host: Some("rebind.attacker.example:43119"),
            ..valid.clone()
        };
        assert!(validate_loopback_mcp_request(&dns_rebind, 43119, &token).is_err());

        let evil_origin = format!("{}evil.example", concat!("https", "://"));
        let browser_csrf = LoopbackMcpHeaders {
            origin: Some(&evil_origin),
            ..valid.clone()
        };
        assert!(validate_loopback_mcp_request(&browser_csrf, 43119, &token).is_err());

        let wrong_token = LoopbackMcpHeaders {
            bearer_token: Some(&"b".repeat(64)),
            ..valid
        };
        assert!(validate_loopback_mcp_request(&wrong_token, 43119, &token).is_err());
    }
}
