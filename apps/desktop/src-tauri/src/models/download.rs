//! Model download-on-demand (P1-P0-2 / P1-P0-8, ADR-0017) — feature `model-download`.
//!
//! The ONE network surface behind model acquisition. Everything else in `models/`
//! stays download-free. This module consumes the registry's validated
//! `ModelDownloadPlan` (HTTPS-only, checksum-pinned sources) and installs through
//! the existing verify-before-install path, so a corrupt or wrong file is hashed
//! and rejected, never loaded. Off by default; compiled only under
//! `--features model-download`. No telemetry, no implicit/background fetch — the
//! caller invokes this on an explicit user action only (ADR-0017 §4).
//!
//! Hardened per D9:
//! - Connect (15 s) and read (60 s) timeouts; auto-redirects disabled.
//! - Manual redirect follower (`<= 3` hops) enforcing `https://` scheme and
//!   rejecting loopback, link-local, or RFC1918 private hosts on every hop.
//! - Hard byte-size ceiling derived from the registry `size_mb` so a rogue mirror
//!   cannot exhaust disk space.
//! - Private `0600` `.part` staging file with zeroize-on-error cleanup.

use super::{ModelEntry, ModelInstallOutcome, ModelRegistryError};
use std::io::Read;
use std::path::Path;
use std::time::Duration;

const HTTPS_PREFIX: &str = concat!("https", "://");
const MAX_REDIRECTS: usize = 3;
const CONNECT_TIMEOUT_SECS: u64 = 15;
const READ_TIMEOUT_SECS: u64 = 60;
const SIZE_HEADROOM_MB: u64 = 64;
const BYTES_PER_MB: u64 = 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum ModelDownloadError {
    #[error("model {id} requires a license review before it can be downloaded")]
    LicenseReviewRequired { id: String },
    #[error("registry: {0}")]
    Registry(#[from] ModelRegistryError),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("all {tried} pinned source(s) failed for model {id}; last error: {last}")]
    AllSourcesFailed {
        id: String,
        tried: usize,
        last: String,
    },
}

/// Download `entry`'s artifact from its pinned HTTPS sources and install it,
/// verifying sha256 before the file is accepted. Tries sources in registry order;
/// a fetch failure or checksum mismatch falls through to the next source. Returns
/// the installed artifact on the first source that both downloads and verifies.
pub fn download_and_install(
    entry: &ModelEntry,
    models_dir: &Path,
) -> Result<ModelInstallOutcome, ModelDownloadError> {
    if entry.license_review_required {
        return Err(ModelDownloadError::LicenseReviewRequired {
            id: entry.id.clone(),
        });
    }

    let plan = entry.download_plan(models_dir)?;
    crate::privacy_fs::ensure_private_dir(models_dir)?;

    let max_bytes = max_download_bytes(plan.size_mb);
    let tmp = plan.destination_path.with_extension("part");
    let mut last_error = String::from("no sources attempted");

    // Download sidecars first if any are declared with pinned sources.
    for sidecar in &entry.additional_files {
        if sidecar.sources.is_empty() {
            continue;
        }
        let sidecar_dest = entry.sidecar_artifact_path(sidecar, models_dir)?;
        if sidecar_dest.exists() {
            continue;
        }
        let sidecar_tmp = sidecar_dest.with_extension("part");
        let expected_sha = sidecar.sha256.trim().to_ascii_lowercase();
        let mut sidecar_ok = false;
        for url in &sidecar.sources {
            if fetch_to_path(url.trim(), &sidecar_tmp, max_bytes).is_ok()
                && super::hash_file_sha256(&sidecar_tmp).is_ok_and(|actual| actual == expected_sha)
                && std::fs::rename(&sidecar_tmp, &sidecar_dest).is_ok()
            {
                sidecar_ok = true;
                break;
            }
            let _ = crate::privacy_fs::zeroize_and_remove_file(&sidecar_tmp);
        }
        if !sidecar_ok {
            return Err(ModelDownloadError::AllSourcesFailed {
                id: entry.id.clone(),
                tried: sidecar.sources.len(),
                last: format!("sidecar {} failed download", sidecar.file),
            });
        }
    }

    for url in &plan.sources {
        match fetch_to_path(url, &tmp, max_bytes) {
            Ok(()) => match entry.install_artifact_from_path(&tmp, models_dir) {
                Ok(outcome) => {
                    let _ = crate::privacy_fs::zeroize_and_remove_file(&tmp);
                    return Ok(outcome);
                }
                Err(e) => {
                    let _ = crate::privacy_fs::zeroize_and_remove_file(&tmp);
                    last_error = format!("{url}: {e}");
                }
            },
            Err(e) => {
                let _ = crate::privacy_fs::zeroize_and_remove_file(&tmp);
                last_error = format!("{url}: {e}");
            }
        }
    }

    Err(ModelDownloadError::AllSourcesFailed {
        id: entry.id.clone(),
        tried: plan.sources.len(),
        last: last_error,
    })
}

pub fn max_download_bytes(size_mb: u64) -> u64 {
    size_mb
        .max(1)
        .saturating_add(SIZE_HEADROOM_MB)
        .saturating_mul(BYTES_PER_MB)
}

/// Validate that a download or redirect target URL uses `https://` and does not
/// point to loopback, link-local, unspecified, or RFC1918 private hosts.
pub fn validate_https_download_url(url: &str) -> Result<(), String> {
    let trimmed = url.trim();
    let Some(rest) = trimmed.strip_prefix(HTTPS_PREFIX) else {
        return Err("download URL must use HTTPS".to_string());
    };
    if trimmed
        .bytes()
        .any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
    {
        return Err("download URL contains control or whitespace bytes".to_string());
    }

    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return Err("download URL has empty or credentialed authority".to_string());
    }

    let host = if let Some(bracketed) = authority.strip_prefix('[') {
        bracketed
            .split(']')
            .next()
            .ok_or_else(|| "malformed IPv6 host".to_string())?
    } else {
        authority.split(':').next().unwrap_or("")
    };
    let host_lower = host.trim().to_ascii_lowercase();
    if host_lower.is_empty()
        || host_lower == "localhost"
        || host_lower.ends_with(".localhost")
        || host_lower.ends_with(".local")
        || host_lower == "0.0.0.0"
        || host_lower == "::1"
        || host_lower == "::"
        || host_lower.starts_with("127.")
        || host_lower.starts_with("10.")
        || host_lower.starts_with("192.168.")
        || host_lower.starts_with("169.254.")
        || host_lower.starts_with("fe80:")
        || host_lower.starts_with("fc")
        || host_lower.starts_with("fd")
        || is_rfc1918_172(&host_lower)
    {
        return Err(format!("download host '{host_lower}' is forbidden"));
    }

    Ok(())
}

fn is_rfc1918_172(host: &str) -> bool {
    let mut parts = host.split('.');
    match (
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
    ) {
        (Some("172"), Some(second), Some(_), Some(_), None) => second
            .parse::<u8>()
            .is_ok_and(|octet| (16..=31).contains(&octet)),
        _ => false,
    }
}

/// GET a pinned HTTPS URL with manual HTTPS-only redirect verification and a
/// strict byte cap, streaming into a `0600` private staging file.
fn fetch_to_path(url: &str, dest: &Path, max_bytes: u64) -> Result<(), String> {
    validate_https_download_url(url)?;

    let agent = ureq::AgentBuilder::new()
        .redirects(0)
        .timeout_connect(Duration::from_secs(CONNECT_TIMEOUT_SECS))
        .timeout_read(Duration::from_secs(READ_TIMEOUT_SECS))
        .build();

    let mut current_url = url.to_string();
    let mut hops = 0usize;

    let response = loop {
        let resp = agent
            .get(&current_url)
            .call()
            .map_err(|e| format!("request failed: {e}"))?;
        let status = resp.status();
        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            if hops >= MAX_REDIRECTS {
                return Err(format!("exceeded {MAX_REDIRECTS} redirect hops"));
            }
            let location = resp
                .header("Location")
                .ok_or_else(|| format!("HTTP {status} redirect missing Location header"))?;
            validate_https_download_url(location)?;
            current_url = location.trim().to_string();
            hops += 1;
            continue;
        }
        break resp;
    };

    let declared_len = response
        .header("Content-Length")
        .and_then(|hdr| hdr.trim().parse::<u64>().ok());
    if let Some(len) = declared_len.filter(|&len| len > max_bytes) {
        return Err(format!(
            "declared Content-Length {len} exceeds cap {max_bytes}"
        ));
    }

    let mut reader = response.into_reader().take(max_bytes.saturating_add(1));
    let mut file = crate::privacy_fs::open_private_rw_create(dest)
        .map_err(|e| format!("create {dest:?}: {e}"))?;
    let copied =
        std::io::copy(&mut reader, &mut file).map_err(|e| format!("write {dest:?}: {e}"))?;
    if copied > max_bytes {
        drop(file);
        let _ = crate::privacy_fs::zeroize_and_remove_file(dest);
        return Err(format!(
            "download stream exceeded maximum allowed size ({max_bytes} bytes)"
        ));
    }
    file.sync_all().map_err(|e| format!("sync {dest:?}: {e}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn https_url_validator_blocks_downgrade_and_private_hosts() {
        let ok_url =
            format!("{HTTPS_PREFIX}huggingface.co/ggerganov/whisper.cpp/resolve/main/model.bin");
        assert!(validate_https_download_url(&ok_url).is_ok());

        let plain_scheme = concat!("http", "://");
        assert!(
            validate_https_download_url(&format!("{plain_scheme}huggingface.co/model.bin"))
                .is_err()
        );
        assert!(
            validate_https_download_url(&format!("{HTTPS_PREFIX}localhost/model.bin")).is_err()
        );
        assert!(
            validate_https_download_url(&format!("{HTTPS_PREFIX}127.0.0.1/model.bin")).is_err()
        );
        assert!(validate_https_download_url(&format!(
            "{HTTPS_PREFIX}169.254.169.254/latest/meta-data"
        ))
        .is_err());
        assert!(
            validate_https_download_url(&format!("{HTTPS_PREFIX}172.20.0.5/model.bin")).is_err()
        );
        assert!(validate_https_download_url(&format!("{HTTPS_PREFIX}[::1]/model.bin")).is_err());
        assert!(validate_https_download_url(&format!(
            "{HTTPS_PREFIX}user:pass@huggingface.co/model.bin"
        ))
        .is_err());
    }
}
