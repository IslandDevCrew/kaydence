//! Build script for `kaydence` desktop backend.
//!
//! In addition to `tauri_build::build()`, enforces the Issue #59 Windows MSVC
//! release optimization contract when `asr-whisper` is enabled: `cmake` 0.1.58
//! strips `/O*` flags on Visual Studio generators (`generator.is_none() && msvc`)
//! and overrides `CMAKE_C_FLAGS_RELEASE` / `CMAKE_CXX_FLAGS_RELEASE` without
//! `/O2`, silently dropping `cl.exe` to `/Od` (~8.2x slower speech recognition).

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

const REQUIRED_TARGETS: [&str; 3] = ["ggml-cpu", "ggml-base", "whisper"];

#[derive(Debug, Clone, PartialEq, Eq)]
struct WindowsWhisperEnv<'a> {
    target_os: &'a str,
    target_env: &'a str,
    profile: &'a str,
    asr_whisper_enabled: bool,
    allow_unoptimized: bool,
    cmake_generator: Option<&'a str>,
    cmake_c_flags_release: Option<&'a str>,
    cmake_cxx_flags_release: Option<&'a str>,
    cl_env: Option<&'a str>,
}

fn has_effective_o2_or_ox(flags: &str) -> bool {
    let mut last_opt: Option<&str> = None;
    for raw_tok in flags.split(|c: char| c.is_whitespace() || c == '"') {
        let tok = raw_tok.trim();
        if matches!(
            tok,
            "/O2"
                | "-O2"
                | "/Ox"
                | "-Ox"
                | "/Od"
                | "-Od"
                | "/O1"
                | "-O1"
                | "/Os"
                | "-Os"
                | "/Ot"
                | "-Ot"
        ) {
            last_opt = Some(tok);
        }
        if matches!(tok, "/Od" | "-Od") {
            return false;
        }
    }
    matches!(last_opt, Some("/O2" | "-O2" | "/Ox" | "-Ox"))
}

fn decode_tlog_or_utf8(bytes: &[u8]) -> String {
    if let Some(body) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        let units: Vec<u16> = body
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    if bytes.iter().take(128).any(|&b| b == 0) && bytes.len() >= 2 {
        let units: Vec<u16> = bytes
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    String::from_utf8_lossy(bytes).into_owned()
}

fn collect_files_named(root: &Path, predicate: &dyn Fn(&Path) -> bool, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_files_named(&path, predicate, out);
        } else if predicate(&path) {
            out.push(path);
        }
    }
}

fn inspect_whisper_out_build(wdir: &Path) -> Result<bool, String> {
    let mut tlogs = Vec::new();
    collect_files_named(
        wdir,
        &|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .map(str::to_ascii_lowercase)
                .is_some_and(|n| n.starts_with("cl.command.") && n.ends_with(".tlog"))
        },
        &mut tlogs,
    );

    if !tlogs.is_empty() {
        for req in REQUIRED_TARGETS {
            let dir = format!("{req}.dir");
            let log = format!("{req}.tlog");
            let mut saw_cmd = false;
            for tlog in &tlogs {
                let mut parts = tlog.strip_prefix(wdir).unwrap_or(tlog).iter();
                if parts.clone().any(|p| p.eq_ignore_ascii_case("debug"))
                    || !parts.any(|p| p.eq_ignore_ascii_case(&dir) || p.eq_ignore_ascii_case(&log))
                {
                    continue;
                }
                let Ok(bytes) = fs::read(tlog) else {
                    continue;
                };
                let decoded = decode_tlog_or_utf8(&bytes);
                for line in decoded.lines() {
                    let trimmed = line.trim();
                    if trimmed.is_empty() || trimmed.starts_with('^') {
                        continue;
                    }
                    saw_cmd = true;
                    if !has_effective_o2_or_ox(trimmed) {
                        return Err(format!(
                            "Issue #59 guard: {} for target '{req}' was compiled without /O2 (or with /Od): {trimmed}",
                            tlog.display()
                        ));
                    }
                }
            }
            if !saw_cmd {
                return Err(format!(
                    "Issue #59 guard: missing Release CL.command tlog entries for '{req}' under {} (found {:?})",
                    wdir.display(),
                    tlogs.iter().filter_map(|p| p.strip_prefix(wdir).ok()).take(8).collect::<Vec<_>>()
                ));
            }
        }
    }

    // Old Visual Studio logs can survive a generator switch. They must
    // never authorize a current Ninja build whose object rules fail.
    let ninja = wdir.join("build.ninja");
    if ninja.is_file() {
        let bytes = fs::read(&ninja)
            .map_err(|err| format!("Issue #59 guard: cannot read {}: {err}", ninja.display()))?;
        let text = decode_tlog_or_utf8(&bytes);
        for req in REQUIRED_TARGETS {
            let marker = format!("{req}.dir");
            let mut objects = 0;
            let mut lines = text.lines().peekable();
            while let Some(line) = lines.next() {
                // Only the output matters. A library link lists objects as inputs.
                let Some((output, _)) = line
                    .strip_prefix("build ")
                    .and_then(|s| s.split_once(".obj:"))
                else {
                    continue;
                };
                if !output.split(['/', '\\']).any(|part| part == marker) {
                    continue;
                }
                objects += 1;
                let mut flags = None;
                while let Some(binding) = lines.next_if(|l| l.starts_with([' ', '\t'])) {
                    if let Some(value) = binding.trim_start().strip_prefix("FLAGS =") {
                        // An unexpanded variable or continued Ninja line could
                        // hide a later /Od. Only literal flags are proof.
                        if value.contains('$') {
                            return Err(format!(
                                "Issue #59 guard: unresolved FLAGS for {output}.obj"
                            ));
                        }
                        if flags.replace(value).is_some() {
                            return Err(format!(
                                "Issue #59 guard: duplicate FLAGS for {output}.obj"
                            ));
                        }
                    }
                }
                if !flags.is_some_and(has_effective_o2_or_ox) {
                    return Err(format!(
                        "Issue #59 guard: {} missing or unoptimized FLAGS for {output}.obj: {flags:?}",
                        ninja.display()
                    ));
                }
            }
            if objects == 0 {
                return Err(format!(
                    "Issue #59 guard: {} had no compiled objects for '{req}'",
                    ninja.display()
                ));
            }
        }
        return Ok(true);
    }

    Ok(!tlogs.is_empty())
}

fn verify_windows_msvc_whisper_release(
    cfg: &WindowsWhisperEnv<'_>,
    cargo_build_dir: Option<&Path>,
) -> Result<(), String> {
    let applies = cfg.target_os == "windows"
        && cfg.target_env == "msvc"
        && cfg.profile == "release"
        && cfg.asr_whisper_enabled
        && !cfg.allow_unoptimized;
    if !applies {
        return Ok(());
    }

    // 1. Inspect actual whisper-rs-sys build artifacts if present (whisper-rs-sys
    //    runs before kaydence's build.rs in the same target/<profile>/build dir).
    let mut verified_artifact = false;
    if let Some(build_dir) = cargo_build_dir {
        if let Ok(entries) = fs::read_dir(build_dir) {
            for entry in entries.flatten() {
                let name = entry.file_name();
                // Cargo 1.100+ separates the package name and unit ID.
                let mut units = Vec::new();
                if name == "whisper-rs-sys" {
                    let children = fs::read_dir(entry.path()).map_err(|err| {
                        format!("Issue #59 guard: cannot read Whisper units: {err}")
                    })?;
                    units.extend(children.flatten().map(|unit| unit.path()));
                } else if name.to_string_lossy().starts_with("whisper-rs-sys-") {
                    units.push(entry.path());
                }
                for unit in units {
                    let out_build = unit.join("out").join("build");
                    if out_build.is_dir() && inspect_whisper_out_build(&out_build)? {
                        verified_artifact = true;
                    }
                }
            }
        }
    }
    if verified_artifact {
        return Ok(());
    }

    // 2. Fallback environment check when build artifacts were external/cached:
    //    Ninja generator avoids cmake-0.1.58's VS flag override; otherwise require
    //    explicit /O2|/Ox in CMAKE_C(XX)_FLAGS_RELEASE or CL.
    let uses_ninja = cfg
        .cmake_generator
        .is_some_and(|g| g.to_ascii_lowercase().contains("ninja"));
    let c_cxx_o2 = cfg
        .cmake_c_flags_release
        .is_some_and(has_effective_o2_or_ox)
        && cfg
            .cmake_cxx_flags_release
            .is_some_and(has_effective_o2_or_ox);
    let cl_o2 = cfg.cl_env.is_some_and(has_effective_o2_or_ox);

    if uses_ninja || c_cxx_o2 || cl_o2 {
        Ok(())
    } else {
        Err(
            "Issue #59 guard: Windows MSVC release build with `asr-whisper` has neither \
             verified /O2 build logs, `CMAKE_GENERATOR=Ninja`, nor `/O2` in \
             `CMAKE_C_FLAGS_RELEASE` + `CMAKE_CXX_FLAGS_RELEASE` (or `CL`). `cmake` 0.1.58 \
             strips `/O2` on Visual Studio generators, causing an 8x ASR slowdown. Set \
             CMAKE_C_FLAGS_RELEASE=\"/nologo /MD /O2 /Ob2 /DNDEBUG /Brepro /W0\" and \
             CMAKE_CXX_FLAGS_RELEASE=\"/nologo /MD /O2 /Ob2 /DNDEBUG /utf-8 /EHsc /Brepro /W0\" \
             (or CMAKE_GENERATOR=Ninja), then clean `-p whisper-rs-sys`."
                .to_string(),
        )
    }
}

fn enforce_issue_59_guard() {
    for var in [
        "CMAKE_GENERATOR",
        "CMAKE_C_FLAGS_RELEASE",
        "CMAKE_CXX_FLAGS_RELEASE",
        "CL",
        "KAYDENCE_ALLOW_UNOPTIMIZED_WHISPER",
    ] {
        println!("cargo:rerun-if-env-changed={var}");
    }

    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    let profile = env::var("PROFILE").unwrap_or_default();
    let asr_whisper_enabled = env::var_os("CARGO_FEATURE_ASR_WHISPER").is_some();
    let allow_unoptimized = env::var("KAYDENCE_ALLOW_UNOPTIMIZED_WHISPER").as_deref() == Ok("1");
    let cmake_generator = env::var("CMAKE_GENERATOR").ok();
    let cmake_c_flags_release = env::var("CMAKE_C_FLAGS_RELEASE").ok();
    let cmake_cxx_flags_release = env::var("CMAKE_CXX_FLAGS_RELEASE").ok();
    let cl_env = env::var("CL").ok();

    // Both build/kaydence-HASH/out and build/kaydence/UNIT/out occur.
    let out_dir = env::var_os("OUT_DIR").map(PathBuf::from);
    let cargo_build_dir = out_dir.as_deref().and_then(|out| {
        out.ancestors()
            .find(|dir| dir.file_name().is_some_and(|name| name == "build"))
    });

    let cfg = WindowsWhisperEnv {
        target_os: &target_os,
        target_env: &target_env,
        profile: &profile,
        asr_whisper_enabled,
        allow_unoptimized,
        cmake_generator: cmake_generator.as_deref(),
        cmake_c_flags_release: cmake_c_flags_release.as_deref(),
        cmake_cxx_flags_release: cmake_cxx_flags_release.as_deref(),
        cl_env: cl_env.as_deref(),
    };

    if let Err(reason) = verify_windows_msvc_whisper_release(&cfg, cargo_build_dir) {
        panic!("{reason}");
    }
}

/// Metal uses Objective-C availability checks for newer features. In an
/// optimized deployment-target build, Rust LTO can drop the weak definition
/// from std. Let the system linker resolve it from the active Apple toolchain.
fn link_apple_availability_runtime() {
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos")
        || env::var_os("CARGO_FEATURE_ASR_WHISPER_METAL").is_none()
    {
        return;
    }
    println!("cargo:rerun-if-env-changed=DEVELOPER_DIR");
    let library = std::process::Command::new("/usr/bin/xcrun")
        .args([
            "--sdk",
            "macosx",
            "clang",
            "--print-file-name=libclang_rt.osx.a",
        ])
        .output()
        .ok()
        .filter(|out| out.status.success())
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .map(|name| PathBuf::from(name.trim()))
        .filter(|file| file.is_absolute() && file.is_file())
        .unwrap_or_else(|| panic!("Metal builds require the active macOS SDK's libclang_rt.osx.a"));
    println!("cargo:rustc-link-arg={}", library.display());
}

fn main() {
    enforce_issue_59_guard();
    link_apple_availability_runtime();
    tauri_build::build();
}
