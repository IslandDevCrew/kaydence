//! Hardened local filesystem helpers for private audio WALs, SQLite stores,
//! Personal Lexicon data, and audit logs (D9 / ADR-0027).
//!
//! Enforces:
//! - `0700` private directories and `0600` private files on Unix (`O_NOFOLLOW`).
//! - macOS Spotlight indexing exclusion (`.metadata_never_index`) and Time Machine
//!   backup exclusion (`com.apple.metadata:com_apple_backup_excludeItem`).
//! - Linux `CACHEDIR.TAG` backup/indexer exclusion marker on the app-data root.
//! - Best-effort content zeroization before unlink (`zeroize_and_remove_file`)
//!   for ephemeral audio WAL files and purged exports.
//! - Release-build `ORT_DYLIB_PATH` verification against a pinned SHA-256 so an
//!   unverified environment variable cannot hijack `load-dynamic` ONNX Runtime.

use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;

pub const SPOTLIGHT_NEVER_INDEX_MARKER: &str = ".metadata_never_index";
pub const CACHEDIR_TAG_FILE: &str = "CACHEDIR.TAG";

const ZERO_CHUNK_BYTES: usize = 64 * 1024;

/// Binary plist encoding of `"com.apple.backupd"`, required by macOS `backupd`
/// for `com.apple.metadata:com_apple_backup_excludeItem`.
#[cfg(target_os = "macos")]
const MACOS_BACKUPD_EXCLUDE_BPLIST: [u8; 61] = [
    98, 112, 108, 105, 115, 116, 48, 48, 95, 16, 17, 99, 111, 109, 46, 97, 112, 112, 108, 101, 46,
    98, 97, 99, 107, 117, 112, 100, 8, 0, 0, 0, 0, 0, 0, 1, 1, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 28,
];

#[cfg(target_os = "macos")]
const MACOS_BACKUP_EXCLUDE_XATTR_CSTR: &[u8] = b"com.apple.metadata:com_apple_backup_excludeItem\0";

#[cfg(target_os = "macos")]
extern "C" {
    fn setxattr(
        path: *const std::os::raw::c_char,
        name: *const std::os::raw::c_char,
        value: *const std::os::raw::c_void,
        size: usize,
        position: u32,
        options: std::os::raw::c_int,
    ) -> std::os::raw::c_int;
}

/// Returns `true` for directory-level privacy markers so retention/purge sweeps
/// do not delete or count them as session artifacts.
pub fn is_privacy_marker_file(path: &Path) -> bool {
    matches!(
        path.file_name().and_then(|name| name.to_str()),
        Some(SPOTLIGHT_NEVER_INDEX_MARKER | CACHEDIR_TAG_FILE)
    )
}

/// Ensure `dir` exists as a non-symlink directory with `0700` permissions on
/// Unix and backup-exclusion metadata on macOS.
pub fn ensure_private_dir(dir: &Path) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    let meta = fs::symlink_metadata(dir)?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "refusing non-directory or symlinked private path: {}",
                dir.display()
            ),
        ));
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }

    apply_backup_exclusion(dir);
    Ok(())
}

/// Ensure the root `$APPDATA` directory is private (`0700`) and carries OS
/// search-indexer and backup exclusion markers.
pub fn ensure_private_app_data_root(app_data_dir: &Path) -> io::Result<()> {
    ensure_private_dir(app_data_dir)?;

    #[cfg(target_os = "macos")]
    {
        let marker = app_data_dir.join(SPOTLIGHT_NEVER_INDEX_MARKER);
        if !marker.exists() {
            let _ = write_private_file(&marker, b"");
        }
    }

    #[cfg(target_os = "linux")]
    {
        let tag = app_data_dir.join(CACHEDIR_TAG_FILE);
        if !tag.exists() {
            let _ = write_private_file(
                &tag,
                b"Signature: 8a477f597d28d172789f06886806bc55\n# Local private dictation data; do not back up.\n",
            );
        }
    }

    Ok(())
}

/// Create/truncate `path` for read+write with `0600` mode on Unix (`O_NOFOLLOW`)
/// and backup-exclusion metadata on macOS.
pub fn open_private_rw_create(path: &Path) -> io::Result<File> {
    if let Some(parent) = path.parent() {
        ensure_private_dir(parent)?;
    }
    reject_symlink_if_exists(path)?;

    let mut opts = OpenOptions::new();
    opts.create(true).truncate(true).read(true).write(true);

    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600).custom_flags(unix_o_nofollow());
    }

    let file = opts.open(path)?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }

    apply_backup_exclusion(path);
    Ok(file)
}

/// Read a private file through a distinct handle without following a symlink.
pub(crate) fn open_private_read(path: &Path) -> io::Result<File> {
    open_private_existing(path, false)
}

/// Reopen for repair with the same symlink protections, never creating or
/// truncating the file before its contents have been checked.
pub(crate) fn open_private_rw_existing(path: &Path) -> io::Result<File> {
    open_private_existing(path, true)
}

fn open_private_existing(path: &Path, writable: bool) -> io::Result<File> {
    // Reject symlinks and special files, including FIFOs that would block a
    // read-only open during orphan recovery.
    if !fs::symlink_metadata(path)?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("refusing non-regular private file: {}", path.display()),
        ));
    }
    let mut opts = OpenOptions::new();
    opts.read(true).write(writable);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(unix_o_nofollow());
    }
    opts.open(path)
}

/// Open `path` for append with `0600` permissions on Unix (`O_NOFOLLOW`).
pub fn open_private_append(path: &Path) -> io::Result<File> {
    if let Some(parent) = path.parent() {
        ensure_private_dir(parent)?;
    }
    reject_symlink_if_exists(path)?;

    let mut opts = OpenOptions::new();
    opts.create(true).append(true).read(true);

    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600).custom_flags(unix_o_nofollow());
    }

    let file = opts.open(path)?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }

    apply_backup_exclusion(path);
    Ok(file)
}

/// Atomically write `bytes` to `path` with `0600` permissions on Unix.
pub fn write_private_file(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = path.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "private file path has no parent directory",
        )
    })?;
    ensure_private_dir(parent)?;
    reject_symlink_if_exists(path)?;

    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("private");
    let tmp_path = parent.join(format!(".{file_name}.{}.tmp", std::process::id()));
    let _ = fs::remove_file(&tmp_path);

    let mut tmp_opts = OpenOptions::new();
    tmp_opts.create_new(true).write(true);

    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        tmp_opts.mode(0o600).custom_flags(unix_o_nofollow());
    }

    let mut tmp_file = tmp_opts.open(&tmp_path)?;
    if let Err(err) = tmp_file
        .write_all(bytes)
        .and_then(|()| tmp_file.sync_data())
    {
        drop(tmp_file);
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }
    drop(tmp_file);

    if let Err(err) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }

    apply_backup_exclusion(path);
    Ok(())
}

/// Tighten permissions (`0600`) and backup exclusion on an already-created file
/// (e.g. a SQLite database opened by `rusqlite`).
pub fn harden_existing_private_file(path: &Path) -> io::Result<()> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err),
    };
    if meta.file_type().is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("refusing symlinked private file: {}", path.display()),
        ));
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }

    apply_backup_exclusion(path);
    Ok(())
}

/// Overwrite regular file contents with zeros (best-effort on CoW filesystems),
/// `sync_data()`, and unlink `path`. Symlinks are unlinked without following.
/// Returns `Ok(false)` when `path` does not exist.
pub fn zeroize_and_remove_file(path: &Path) -> io::Result<bool> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(err),
    };

    let file_type = meta.file_type();
    if file_type.is_symlink() {
        fs::remove_file(path)?;
        return Ok(true);
    }
    if !file_type.is_file() {
        return Ok(false);
    }

    let len = meta.len();
    if len > 0 {
        let mut opts = OpenOptions::new();
        opts.write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.custom_flags(unix_o_nofollow());
        }
        if let Ok(mut file) = opts.open(path) {
            let _ = overwrite_with_zeros(&mut file, len);
        }
    }

    match fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err),
    }
}

fn overwrite_with_zeros(file: &mut File, len: u64) -> io::Result<()> {
    file.seek(SeekFrom::Start(0))?;
    let zeros = [0_u8; ZERO_CHUNK_BYTES];
    let mut remaining = len;
    while remaining > 0 {
        let chunk = (remaining as usize).min(ZERO_CHUNK_BYTES);
        file.write_all(&zeros[..chunk])?;
        remaining -= chunk as u64;
    }
    file.sync_data()
}

fn reject_symlink_if_exists(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("refusing symlinked private file: {}", path.display()),
        )),
        Ok(_) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

#[cfg(target_os = "macos")]
const fn unix_o_nofollow() -> i32 {
    0x0100
}

#[cfg(all(unix, not(target_os = "macos")))]
const fn unix_o_nofollow() -> i32 {
    // O_NOFOLLOW is 0o400000 (0x20000) on x86_64/riscv64 Linux and 0o100000
    // (0x8000) on aarch64/arm Linux.
    #[cfg(any(target_arch = "aarch64", target_arch = "arm"))]
    {
        0o100000
    }
    #[cfg(not(any(target_arch = "aarch64", target_arch = "arm")))]
    {
        0o400000
    }
}

fn apply_backup_exclusion(path: &Path) {
    #[cfg(target_os = "macos")]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;

        // XATTR_NOFOLLOW = 0x0001 on macOS.
        const XATTR_NOFOLLOW: std::os::raw::c_int = 0x0001;

        let Ok(c_path) = CString::new(path.as_os_str().as_bytes()) else {
            return;
        };
        unsafe {
            let _ = setxattr(
                c_path.as_ptr(),
                MACOS_BACKUP_EXCLUDE_XATTR_CSTR.as_ptr().cast(),
                MACOS_BACKUPD_EXCLUDE_BPLIST.as_ptr().cast(),
                MACOS_BACKUPD_EXCLUDE_BPLIST.len(),
                0,
                XATTR_NOFOLLOW,
            );
        }
    }

    #[cfg(not(target_os = "macos"))]
    {
        let _ = path;
    }
}

/// Validate `ORT_DYLIB_PATH` against an expected SHA-256 in release builds.
///
/// Debug builds allow unpinned `ORT_DYLIB_PATH` for local SDK ergonomics unless
/// an explicit `expected_sha256` is supplied. Release builds fail closed unless
/// `expected_sha256` is a valid 64-hex SHA-256 matching the dylib file on disk.
pub fn validate_ort_dylib_override(
    is_release: bool,
    dylib_path: Option<&Path>,
    expected_sha256: Option<&str>,
) -> Result<(), String> {
    let Some(path) = dylib_path else {
        return Ok(());
    };
    if !is_release && expected_sha256.is_none() {
        return Ok(());
    }

    let expected = expected_sha256
        .map(str::trim)
        .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| {
            "ORT_DYLIB_PATH rejected in release build: KAYDENCE_ORT_DYLIB_SHA256 (64-hex SHA-256) is required"
                .to_string()
        })?
        .to_ascii_lowercase();

    let meta = fs::symlink_metadata(path)
        .map_err(|err| format!("ORT_DYLIB_PATH stat failed ({}): {err}", path.display()))?;
    if !meta.file_type().is_file() {
        return Err(format!(
            "ORT_DYLIB_PATH rejected: {} is not a regular file",
            path.display()
        ));
    }

    let actual = sha256_file_hex(path)
        .map_err(|err| format!("ORT_DYLIB_PATH read failed ({}): {err}", path.display()))?;
    if actual != expected {
        return Err(format!(
            "ORT_DYLIB_PATH SHA-256 mismatch for {}: expected {expected}, actual {actual}",
            path.display()
        ));
    }
    Ok(())
}

/// Enforce release-build `ORT_DYLIB_PATH` hygiene at startup before any ONNX
/// session can initialize. Returns a warning string if an unverified override
/// was scrubbed.
pub fn sanitize_ort_dylib_env_for_release() -> Option<String> {
    let dylib_os = std::env::var_os("ORT_DYLIB_PATH")?;
    let dylib_path = std::path::PathBuf::from(dylib_os);
    let expected_sha = std::env::var("KAYDENCE_ORT_DYLIB_SHA256").ok();
    let is_release = cfg!(not(debug_assertions));

    match validate_ort_dylib_override(is_release, Some(&dylib_path), expected_sha.as_deref()) {
        Ok(()) => None,
        Err(reason) => {
            std::env::remove_var("ORT_DYLIB_PATH");
            Some(reason)
        }
    }
}

fn sha256_file_hex(path: &Path) -> io::Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0_u8; ZERO_CHUNK_BYTES];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    let mut out = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "kaydence-privacy-fs-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn ensure_private_dir_and_file_set_strict_unix_permissions() {
        let dir = temp_dir("perms");
        ensure_private_app_data_root(&dir).unwrap();
        let secret = dir.join("sessions").join("sample.wav");
        let mut f = open_private_rw_create(&secret).unwrap();
        f.write_all(b"sensitive voice samples").unwrap();
        drop(f);

        let json_path = dir.join("settings.json");
        write_private_file(&json_path, b"{\"ok\":true}").unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let root_mode = fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
            let sessions_mode = fs::metadata(dir.join("sessions"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            let file_mode = fs::metadata(&secret).unwrap().permissions().mode() & 0o777;
            let json_mode = fs::metadata(&json_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(root_mode, 0o700);
            assert_eq!(sessions_mode, 0o700);
            assert_eq!(file_mode, 0o600);
            assert_eq!(json_mode, 0o600);
        }

        #[cfg(target_os = "macos")]
        assert!(dir.join(SPOTLIGHT_NEVER_INDEX_MARKER).exists());

        #[cfg(target_os = "linux")]
        assert!(dir.join(CACHEDIR_TAG_FILE).exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn repair_open_neither_creates_nor_truncates_private_files() {
        let dir = temp_dir("repair");
        ensure_private_dir(&dir).unwrap();
        assert_eq!(
            open_private_read(&dir).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        let path = dir.join("sample.wav");
        assert_eq!(
            open_private_rw_existing(&path).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        write_private_file(&path, b"original").unwrap();
        let mut file = open_private_rw_existing(&path).unwrap();
        file.write_all(b"O").unwrap();
        drop(file);
        assert_eq!(fs::read(path).unwrap(), b"Original");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn zeroize_and_remove_file_overwrites_and_unlinks() {
        let dir = temp_dir("zeroize");
        let path = dir.join("utterance.wav");
        write_private_file(&path, &[0xAA; 8192]).unwrap();
        assert!(path.exists());

        assert!(zeroize_and_remove_file(&path).unwrap());
        assert!(!path.exists());
        assert!(!zeroize_and_remove_file(&path).unwrap());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn ort_dylib_override_requires_matching_sha256_in_release() {
        let dir = temp_dir("ort");
        let dylib = dir.join("libonnxruntime.dylib");
        write_private_file(&dylib, b"fake-ort-binary").unwrap();
        let expected = sha256_file_hex(&dylib).unwrap();

        // Debug without sha256 is permitted.
        assert!(validate_ort_dylib_override(false, Some(&dylib), None).is_ok());

        // Release without sha256 fails closed.
        assert!(validate_ort_dylib_override(true, Some(&dylib), None).is_err());

        // Release with wrong sha256 fails closed.
        let wrong = "0".repeat(64);
        assert!(validate_ort_dylib_override(true, Some(&dylib), Some(&wrong)).is_err());

        // Release with matching sha256 succeeds.
        assert!(validate_ort_dylib_override(true, Some(&dylib), Some(&expected)).is_ok());

        let _ = fs::remove_dir_all(&dir);
    }
}
