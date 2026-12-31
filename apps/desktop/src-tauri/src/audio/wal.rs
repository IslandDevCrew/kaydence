//! Write-ahead audio log (WAL) — non-negotiable #2: never lose a word.
//!
//! Samples hit this on-disk file *before* the ASR engine sees them
//! (`audio/AGENTS.md` invariant 2). A `kill -9` at any moment must leave a
//! recoverable, playable file — enforced by the crash-recovery test in
//! `tests/` below, which SIGKILLs a real child process mid-write.
//!
//! Format: standard 44-byte PCM WAV header + little-endian samples. The header
//! is written first with placeholder sizes; sizes are patched on `finalize()`.
//! Because a crash leaves stale placeholder sizes, `recover()` patches the
//! header from the *actual* file length — a truncated file is still playable
//! up to its last flushed sample. The header is hand-rolled (44 fixed bytes,
//! fully covered by tests) to keep the WAL core dependency-free.
//!
//! fsync discipline (invariant 2): sync with the first audio on the drain
//! thread, at every `SYNC_INTERVAL_SAMPLES` boundary and at finalize.
//! Between syncs the OS page cache may hold up to
//! ~5 s of audio; a *machine* crash can lose only that window, a *process*
//! crash loses nothing already `write()`ten.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// Engines expect 16 kHz mono f32 at the module boundary (`audio/AGENTS.md`);
/// the WAL stores i16 PCM (half the bytes, universally playable).
pub const SAMPLE_RATE: u32 = 16_000;
pub const CHANNELS: u16 = 1;
pub const BITS_PER_SAMPLE: u16 = 16;

/// Sync every 5 s of audio (invariant 2: "fsync at every 5 s mark").
pub const SYNC_INTERVAL_SAMPLES: u64 = (SAMPLE_RATE as u64) * 5;

const HEADER_LEN: u64 = 44;
const RIFF_OVERHEAD: u32 = 36;

/// Errors from the WAL layer. No `unwrap()` outside tests (root §9).
#[derive(Debug, thiserror::Error)]
pub enum WalError {
    #[error("wal io: {0}")]
    Io(#[from] std::io::Error),
    #[error("not a recoverable wal file: {0}")]
    NotRecoverable(String),
}

/// An open write-ahead session file. One per dictation session.
pub struct WalWriter {
    file: File,
    path: PathBuf,
    samples_written: u64,
    samples_since_sync: u64,
}

impl WalWriter {
    /// Create `sessions/{session}.wav` under `dir`, writing the header
    /// immediately so the file is identifiable from byte 0.
    ///
    /// Enforces `0700` directory and `0600` file permissions on Unix plus OS
    /// backup-exclusion metadata via `crate::privacy_fs` (D9).
    pub fn create(dir: &Path, session: &str) -> Result<Self, WalError> {
        let path = dir.join(format!("{session}.wav"));
        // The private opener already secures the immediate parent.
        if path.parent() != Some(dir) {
            crate::privacy_fs::ensure_private_dir(dir)?;
        }
        let mut file = crate::privacy_fs::open_private_rw_create(&path)?;
        file.write_all(&wav_header(0))?;
        // No audio exists yet. The header is already visible after write_all,
        // including to a recovery process. Keep the device flush off the
        // hotkey path and sync it with the first nonempty block below.
        Ok(Self {
            file,
            path,
            samples_written: 0,
            samples_since_sync: 0,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn samples_written(&self) -> u64 {
        self.samples_written
    }

    /// Append f32 samples (capture format), stored as i16 PCM. Write-ahead:
    /// callers MUST invoke this before handing the same samples to the engine.
    pub fn append(&mut self, samples: &[f32]) -> Result<(), WalError> {
        if samples.is_empty() {
            return Ok(());
        }
        // Convert on the capture task (not the RT callback — that only feeds
        // the ring buffer; see audio/AGENTS.md invariant 1).
        let mut buf = Vec::with_capacity(samples.len() * 2);
        for &s in samples {
            let clamped = (s.clamp(-1.0, 1.0) * i16::MAX as f32) as i16;
            buf.extend_from_slice(&clamped.to_le_bytes());
        }
        let write_res = self.file.write_all(&buf);
        buf.fill(0);
        write_res?;
        let first_block = self.samples_written == 0;
        self.samples_written += samples.len() as u64;
        self.samples_since_sync += samples.len() as u64;
        if first_block {
            // Include the new file's metadata and first samples. A resampler
            // may have produced empty output before this block.
            self.file.sync_all()?;
        } else if self.samples_since_sync >= SYNC_INTERVAL_SAMPLES {
            self.file.sync_data()?;
        }
        // Keep the periodic checkpoint anchored to capture start.
        self.samples_since_sync %= SYNC_INTERVAL_SAMPLES;
        Ok(())
    }

    /// Patch the header sizes and fsync. The file is complete and playable.
    pub fn finalize(mut self) -> Result<PathBuf, WalError> {
        let data_len = match checked_data_len(&self.path, self.samples_written * 2) {
            Ok(len) => len,
            Err(err) => {
                // Preserve the last samples even if RIFF cannot describe them.
                self.file.sync_all()?;
                return Err(err);
            }
        };
        self.file.seek(SeekFrom::Start(0))?;
        self.file.write_all(&wav_header(data_len))?;
        self.file.sync_all()?;
        Ok(self.path)
    }
}

/// Outcome of recovering one orphaned WAL file after a crash.
#[derive(Debug, PartialEq, Eq)]
pub struct Recovered {
    pub path: PathBuf,
    pub samples: u64,
}

#[derive(Debug, PartialEq)]
pub struct WalSamples {
    pub path: PathBuf,
    pub sample_rate: u32,
    pub samples: Vec<f32>,
}

/// Patch a (possibly crash-truncated) WAL file's header from its actual length
/// so it is playable, returning the recovered sample count. Idempotent.
pub fn recover(path: &Path) -> Result<Recovered, WalError> {
    let (_, data_len) = open_recovered(path)?;
    Ok(Recovered {
        path: path.to_path_buf(),
        samples: u64::from(data_len) / 2,
    })
}

/// Leave the checked handle positioned at the first sample. A completed WAL
/// was already synced by finalize and needs no write access or second sync.
fn open_recovered(path: &Path) -> Result<(File, u32), WalError> {
    let mut file = crate::privacy_fs::open_private_read(path)?;
    let (data_len, canonical) = inspect_wal(path, &mut file)?;
    if canonical {
        return Ok((file, data_len));
    }

    // Recheck the actual handle we will mutate in case the file changed.
    let mut file = crate::privacy_fs::open_private_rw_existing(path)?;
    let (data_len, canonical) = inspect_wal(path, &mut file)?;
    if !canonical {
        file.set_len(HEADER_LEN + u64::from(data_len))?;
        file.seek(SeekFrom::Start(0))?;
        file.write_all(&wav_header(data_len))?;
        file.sync_all()?;
    }
    Ok((file, data_len))
}

fn inspect_wal(path: &Path, file: &mut File) -> Result<(u32, bool), WalError> {
    let actual_len = file.metadata()?.len();
    if actual_len < HEADER_LEN {
        return Err(WalError::NotRecoverable(format!(
            "{}: {} bytes is shorter than a WAV header",
            path.display(),
            actual_len
        )));
    }
    let mut header = [0u8; HEADER_LEN as usize];
    file.read_exact(&mut header)?;
    if &header[..4] != b"RIFF" {
        return Err(WalError::NotRecoverable(format!(
            "{}: missing RIFF magic",
            path.display()
        )));
    }
    validate_recoverable_header_shape(path, &header)?;
    // A torn final byte requires a repair even if all header fields match.
    let payload = actual_len - HEADER_LEN;
    let data_len = checked_data_len(path, payload & !1)?;
    Ok((data_len, payload & 1 == 0 && header == wav_header(data_len)))
}

fn checked_data_len(path: &Path, len: u64) -> Result<u32, WalError> {
    if len > u64::from(u32::MAX - RIFF_OVERHEAD) {
        return Err(WalError::NotRecoverable(format!(
            "{}: audio exceeds WAV size limit",
            path.display()
        )));
    }
    Ok(len as u32)
}

/// Read only complete samples of an active WAL. Never recover or patch its
/// placeholder header, nor share a seek cursor with the capture drain.
#[cfg(desktop)]
pub(crate) fn read_live_tail(path: &Path) -> Result<(u64, Vec<f32>), WalError> {
    let mut file = crate::privacy_fs::open_private_read(path)?;
    let mut header = [0; HEADER_LEN as usize];
    file.read_exact(&mut header)?;
    validate_recoverable_header_shape(path, &header)?;
    let total = file.metadata()?.len().saturating_sub(HEADER_LEN) / 2;
    let count = total.min(u64::from(SAMPLE_RATE) * 10);
    file.seek(SeekFrom::Start(HEADER_LEN + (total - count) * 2))?;
    let mut bytes = vec![0; count as usize * 2];
    file.read_exact(&mut bytes)?;
    let samples = bytes
        .chunks_exact(2)
        .map(|pair| i16::from_le_bytes([pair[0], pair[1]]) as f32 / i16::MAX as f32)
        .collect();
    bytes.fill(0);
    Ok((total, samples))
}

/// Recover and read a WAL file back into the engine-facing 16 kHz mono f32
/// boundary. This is intentionally separate from `WalWriter`: ASR consumes only
/// audio that has already landed on disk.
pub fn read_samples(path: &Path) -> Result<WalSamples, WalError> {
    let (file, data_len) = open_recovered(path)?;
    // Read at most one extra byte to detect growth after the length check.
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(data_len as usize + 1)
        .map_err(std::io::Error::other)?;
    let read = file.take(u64::from(data_len) + 1).read_to_end(&mut bytes);
    if read.is_err() || bytes.len() != data_len as usize {
        bytes.fill(0);
        read?;
        return Err(WalError::NotRecoverable(format!(
            "{}: audio length changed while reading",
            path.display()
        )));
    }
    let samples = bytes
        .chunks_exact(2)
        .map(|chunk| {
            let sample = i16::from_le_bytes([chunk[0], chunk[1]]);
            (sample as f32 / i16::MAX as f32).clamp(-1.0, 1.0)
        })
        .collect::<Vec<_>>();

    bytes.fill(0);
    Ok(WalSamples {
        path: path.to_path_buf(),
        sample_rate: SAMPLE_RATE,
        samples,
    })
}

/// Scan a sessions directory for WAL files and recover each in place.
/// Called on launch: orphans are then re-transcribed or surfaced by history/
/// (`history/AGENTS.md`). Unrecoverable files are skipped, never deleted —
/// deletion is the user's call (non-negotiable #2).
pub fn recover_dir(dir: &Path) -> Result<Vec<Recovered>, WalError> {
    let mut out = Vec::new();
    if !dir.exists() {
        return Ok(out);
    }
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        if path.extension().and_then(|e| e.to_str()) == Some("wav") {
            if let Ok(r) = recover(&path) {
                out.push(r);
            }
        }
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(out)
}

/// Overwrite a WAL file with zeros and remove it from disk (ephemeral WAL mode
/// on successful `Injected` or `SecureField` refusal, D9).
pub fn zeroize_and_remove_wal(path: &Path) -> Result<bool, WalError> {
    Ok(crate::privacy_fs::zeroize_and_remove_file(path)?)
}

/// The 44-byte canonical PCM WAV header for our fixed format.
fn wav_header(data_len: u32) -> [u8; 44] {
    let byte_rate = SAMPLE_RATE * CHANNELS as u32 * (BITS_PER_SAMPLE as u32 / 8);
    let block_align = CHANNELS * (BITS_PER_SAMPLE / 8);
    let mut h = [0u8; 44];
    h[0..4].copy_from_slice(b"RIFF");
    h[4..8].copy_from_slice(&(RIFF_OVERHEAD + data_len).to_le_bytes());
    h[8..12].copy_from_slice(b"WAVE");
    h[12..16].copy_from_slice(b"fmt ");
    h[16..20].copy_from_slice(&16u32.to_le_bytes()); // PCM fmt chunk size
    h[20..22].copy_from_slice(&1u16.to_le_bytes()); // PCM
    h[22..24].copy_from_slice(&CHANNELS.to_le_bytes());
    h[24..28].copy_from_slice(&SAMPLE_RATE.to_le_bytes());
    h[28..32].copy_from_slice(&byte_rate.to_le_bytes());
    h[32..34].copy_from_slice(&block_align.to_le_bytes());
    h[34..36].copy_from_slice(&BITS_PER_SAMPLE.to_le_bytes());
    h[36..40].copy_from_slice(b"data");
    h[40..44].copy_from_slice(&data_len.to_le_bytes());
    h
}

fn validate_recoverable_header_shape(
    path: &Path,
    header: &[u8; HEADER_LEN as usize],
) -> Result<(), WalError> {
    if &header[0..4] != b"RIFF"
        || &header[8..12] != b"WAVE"
        || &header[12..16] != b"fmt "
        || &header[36..40] != b"data"
    {
        return Err(WalError::NotRecoverable(format!(
            "{}: missing canonical WAV header",
            path.display()
        )));
    }

    let pcm = u16::from_le_bytes(header[20..22].try_into().unwrap());
    let channels = u16::from_le_bytes(header[22..24].try_into().unwrap());
    let sample_rate = u32::from_le_bytes(header[24..28].try_into().unwrap());
    let bits = u16::from_le_bytes(header[34..36].try_into().unwrap());
    if pcm != 1 || channels != CHANNELS || sample_rate != SAMPLE_RATE || bits != BITS_PER_SAMPLE {
        return Err(WalError::NotRecoverable(format!(
            "{}: unsupported WAV format pcm={} channels={} rate={} bits={}",
            path.display(),
            pcm,
            channels,
            sample_rate,
            bits
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::OpenOptions;

    fn tmp() -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "kaydence-wal-test-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    /// Parse the fixed header fields we write, for assertions.
    fn parse_header(bytes: &[u8]) -> (u32, u16, u16, u32) {
        let rate = u32::from_le_bytes(bytes[24..28].try_into().unwrap());
        let ch = u16::from_le_bytes(bytes[22..24].try_into().unwrap());
        let bits = u16::from_le_bytes(bytes[34..36].try_into().unwrap());
        let data_len = u32::from_le_bytes(bytes[40..44].try_into().unwrap());
        (rate, ch, bits, data_len)
    }

    #[test]
    fn empty_session_has_a_recoverable_header_before_any_audio() {
        let dir = tmp();
        let mut writer = WalWriter::create(&dir, "01EMPTY").unwrap();
        writer.append(&[]).unwrap();
        let path = writer.path().to_owned();
        assert_eq!(std::fs::read(&path).unwrap(), wav_header(0));
        drop(writer);
        assert_eq!(recover(&path).unwrap().samples, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn first_block_sync_preserves_the_five_second_checkpoint_and_tail() {
        let dir = tmp();
        let mut writer = WalWriter::create(&dir, "01FIRST").unwrap();
        writer.append(&[]).unwrap();
        writer.append(&[0.25; 13]).unwrap();
        let path = writer.path().to_owned();
        assert_eq!(std::fs::metadata(&path).unwrap().len(), HEADER_LEN + 26);
        assert_eq!(writer.samples_since_sync, 13);
        writer
            .append(&vec![0.2; SYNC_INTERVAL_SAMPLES as usize - 9])
            .unwrap();
        assert_eq!(writer.samples_since_sync, 4);
        drop(writer);
        assert_eq!(recover(&path).unwrap().samples, SYNC_INTERVAL_SAMPLES + 4);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn finalize_produces_playable_wav_with_correct_sizes() {
        let dir = tmp();
        let mut w = WalWriter::create(&dir, "01TEST").unwrap();
        let samples: Vec<f32> = (0..SAMPLE_RATE).map(|i| (i as f32 * 0.001).sin()).collect();
        w.append(&samples).unwrap();
        let path = w.finalize().unwrap();

        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(&bytes[0..4], b"RIFF");
        let (rate, ch, bits, data_len) = parse_header(&bytes);
        assert_eq!((rate, ch, bits), (SAMPLE_RATE, CHANNELS, BITS_PER_SAMPLE));
        assert_eq!(data_len as usize, samples.len() * 2);
        assert_eq!(bytes.len() as u64, HEADER_LEN + data_len as u64);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn finalized_wal_reads_and_recovery_leave_the_file_untouched() {
        let dir = tmp();
        let mut writer = WalWriter::create(&dir, "01FINAL").unwrap();
        writer.append(&[-1.0, 0.0, 1.0]).unwrap();
        let path = writer.finalize().unwrap();
        let file = OpenOptions::new().write(true).open(&path).unwrap();
        // Backdate so even coarse timestamp resolution catches a rewrite.
        file.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000))
            .unwrap();
        drop(file);
        let original = std::fs::metadata(&path).unwrap().permissions();
        let mut readonly = original.clone();
        readonly.set_readonly(true);
        std::fs::set_permissions(&path, readonly).unwrap();
        let before = std::fs::metadata(&path).unwrap().modified().unwrap();

        let samples = read_samples(&path).unwrap();
        assert_eq!(samples.samples, [-1.0, 0.0, 1.0]);
        assert_eq!(recover(&path).unwrap().samples, 3);
        assert_eq!(
            std::fs::metadata(&path).unwrap().modified().unwrap(),
            before
        );
        std::fs::set_permissions(&path, original).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_repairs_torn_byte_and_noncanonical_header_fields() {
        let dir = tmp();
        let mut writer = WalWriter::create(&dir, "01REPAIR").unwrap();
        writer.append(&[1.0, -1.0]).unwrap();
        let path = writer.finalize().unwrap();
        let original = std::fs::read(&path).unwrap();
        // An odd payload must be repaired even when the header still matches
        // the number of complete samples. Check stale RIFF and format fields too.
        for offset in [original.len(), 4, 16, 28, 32, 40] {
            let mut broken = original.clone();
            if offset == original.len() {
                broken.push(0xAB);
            } else {
                broken[offset] ^= 1;
            }
            std::fs::write(&path, broken).unwrap();
            assert_eq!(read_samples(&path).unwrap().samples, [1.0, -1.0]);
            assert_eq!(std::fs::read(&path).unwrap(), original);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn riff_size_includes_the_header_without_overflow() {
        let path = Path::new("oversize.wav");
        let limit = u64::from(u32::MAX) - 36;
        assert_eq!(u64::from(checked_data_len(path, limit).unwrap()), limit);
        assert!(matches!(
            checked_data_len(path, limit + 1),
            Err(WalError::NotRecoverable(_))
        ));
    }

    #[cfg(unix)]
    #[test]
    fn read_and_recovery_refuse_symlinks_without_repairing_the_target() {
        let dir = tmp();
        let mut writer = WalWriter::create(&dir, "01TARGET").unwrap();
        writer.append(&[1.0]).unwrap();
        let target = writer.path().to_path_buf();
        drop(writer); // A followed symlink would patch this placeholder.
        let before = std::fs::read(&target).unwrap();
        let link = dir.join("link.wav");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(read_samples(&link).is_err());
        assert!(recover(&link).is_err());
        assert!(crate::privacy_fs::open_private_rw_existing(&link).is_err());
        assert_eq!(std::fs::read(&target).unwrap(), before);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn recover_patches_a_torn_file_from_actual_length() {
        let dir = tmp();
        let mut w = WalWriter::create(&dir, "01TORN").unwrap();
        w.append(&vec![0.5f32; 4000]).unwrap();
        let path = w.path().to_path_buf();
        drop(w); // simulate crash: no finalize, header still says data_len=0

        // Tear the file: add one torn trailing byte like an interrupted write.
        let mut f = OpenOptions::new().append(true).open(&path).unwrap();
        f.write_all(&[0xAB]).unwrap();
        drop(f);

        let r = recover(&path).unwrap();
        assert_eq!(r.samples, 4000);
        let bytes = std::fs::read(&path).unwrap();
        let (_, _, _, data_len) = parse_header(&bytes);
        assert_eq!(data_len, 8000); // torn byte truncated, sizes patched
        assert_eq!(bytes.len() as u64, HEADER_LEN + 8000);

        // Idempotent.
        let r2 = recover(&path).unwrap();
        assert_eq!(r2.samples, 4000);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn recover_dir_skips_garbage_and_recovers_the_rest() {
        let dir = tmp();
        let mut w = WalWriter::create(&dir, "01GOOD").unwrap();
        w.append(&vec![0.1f32; 100]).unwrap();
        drop(w); // orphan
        std::fs::write(dir.join("junk.wav"), b"not a wav").unwrap();
        std::fs::write(dir.join("noise.txt"), b"ignored").unwrap();

        let recovered = recover_dir(&dir).unwrap();
        assert_eq!(recovered.len(), 1);
        assert_eq!(recovered[0].samples, 100);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn short_utterance_survives_without_finalize() {
        // Pitfall P1 floor: a 0.3 s clip written before a crash is recoverable.
        let dir = tmp();
        let n = (SAMPLE_RATE as usize) * 3 / 10; // 0.3 s
        let mut w = WalWriter::create(&dir, "01SHORT").unwrap();
        w.append(&vec![0.2f32; n]).unwrap();
        let path = w.path().to_path_buf();
        drop(w);
        let r = recover(&path).unwrap();
        assert_eq!(r.samples as usize, n);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_samples_recovers_and_decodes_wal_for_engine_input() {
        let dir = tmp();
        let expected = [-1.0f32, -0.5, 0.0, 0.5, 1.0];
        let mut w = WalWriter::create(&dir, "01READ").unwrap();
        w.append(&expected).unwrap();
        let path = w.path().to_path_buf();
        drop(w); // no finalize: read_samples must recover before reading

        let decoded = read_samples(&path).unwrap();

        assert_eq!(&std::fs::read(&path).unwrap()[..44], &wav_header(10));
        assert_eq!(decoded.path, path);
        assert_eq!(decoded.sample_rate, SAMPLE_RATE);
        assert_eq!(decoded.samples.len(), expected.len());
        for (actual, expected) in decoded.samples.iter().zip(expected) {
            assert!((actual - expected).abs() < 0.001);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_samples_rejects_wrong_wav_shape() {
        let dir = tmp();
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("bad.wav");
        let mut header = wav_header(0);
        header[22..24].copy_from_slice(&2u16.to_le_bytes());
        std::fs::write(&path, header).unwrap();

        let err = read_samples(&path).unwrap_err();

        assert!(matches!(err, WalError::NotRecoverable(_)));
        assert_eq!(std::fs::read(&path).unwrap(), header);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn wal_writer_enforces_private_permissions_and_zeroize_unlink() {
        let dir = tmp();
        let mut w = WalWriter::create(&dir, "01PRIV").unwrap();
        w.append(&[0.25, -0.25, 0.5, -0.5]).unwrap();
        let path = w.finalize().unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let dir_mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
            let file_mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(dir_mode, 0o700);
            assert_eq!(file_mode, 0o600);
        }

        assert!(zeroize_and_remove_wal(&path).unwrap());
        assert!(!path.exists());
        assert!(!zeroize_and_remove_wal(&path).unwrap());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
