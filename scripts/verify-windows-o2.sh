#!/usr/bin/env bash
# verify-windows-o2.sh — Issue #59 CI & release regression gate.
#
# Verifies that Windows release builds of whisper-rs-sys compiled `ggml-cpu`,
# `ggml-base`, and `whisper` WITH optimization (`/O2`, `-O2`, `/Ox`, or `-Ox`)
# and WITHOUT `/Od` or `-Od`.
#
# Root cause guarded against: `cmake` crate 0.1.58 overrides
# `CMAKE_C_FLAGS_RELEASE` and `CMAKE_CXX_FLAGS_RELEASE` with `-nologo -MD -Brepro -W0`
# on MSVC Visual Studio generators (`generator.is_none() && msvc`), stripping `/O2`
# so `cl.exe` falls back to `/Od` (~8.2x slower ASR).
#
# Supports both:
#   - MSBuild Visual Studio generators (UTF-16LE / UTF-8 `CL.command.*.tlog`)
#   - Ninja generators (`build.ninja` / `CMakeCache.txt`)
#
# Usage:
#   bash scripts/verify-windows-o2.sh <target-profile-dir>
#   bash scripts/verify-windows-o2.sh --self-test
set -euo pipefail

usage() {
  cat <<'EOF'
usage: bash scripts/verify-windows-o2.sh <target-release-dir> | --self-test

Examples:
  bash scripts/verify-windows-o2.sh target/release
  bash scripts/verify-windows-o2.sh target/x86_64-pc-windows-msvc/release
  bash scripts/verify-windows-o2.sh --self-test
EOF
}

if [ "${1:-}" = "-h" ] || [ "${1:-}" = "--help" ]; then
  usage
  exit 0
fi

resolve_python() {
  for cand in python3 python; do
    if command -v "$cand" >/dev/null 2>&1 && "$cand" -c "import sys; sys.exit(0)" >/dev/null 2>&1; then
      echo "$cand"
      return 0
    fi
  done
  echo "FAIL: working python3/python interpreter not found" >&2
  return 2
}

to_py_path() {
  if command -v cygpath >/dev/null 2>&1; then
    cygpath -m "$1"
  else
    printf '%s\n' "$1"
  fi
}

run_check() {
  local target_dir="$1"
  local py py_target
  py="$(resolve_python)"
  py_target="$(to_py_path "$target_dir")"
  "$py" - "$py_target" <<'PY'
import os, pathlib, re, sys

target_dir = pathlib.Path(sys.argv[1])
in_gha = os.environ.get("GITHUB_ACTIONS") == "true"

def emit_fail(msg: str) -> None:
    print(f"FAIL: {msg}", file=sys.stderr)
    if in_gha:
        print(f"::error::{msg}", file=sys.stdout)

if not target_dir.is_dir():
    emit_fail(f"cargo target directory not found: {target_dir}")
    sys.exit(2)

build_root = target_dir / "build"
# Before Cargo 1.100 the unit ID was appended to the package name.
# A shared cache can contain both layouts. Check every matching build.
find_dirs = build_root.glob if build_root.is_dir() else target_dir.rglob
whisper_dirs = sorted(
    p for pattern in ("whisper-rs-sys-*/out/build", "whisper-rs-sys/*/out/build")
    for p in find_dirs(pattern) if p.is_dir()
)

if not whisper_dirs:
    emit_fail(f"no whisper-rs-sys out/build directory found under {target_dir}")
    sys.exit(2)

REQUIRED_TARGETS = ("ggml-cpu", "ggml-base", "whisper")
OPT_RE = re.compile(r"(?:^|[\s\"])([/-]O(?:2|x))(?=$|[\s\"])")
OD_RE = re.compile(r"(?:^|[\s\"])([/-]Od)(?=$|[\s\"])")

def decode_text(path: pathlib.Path) -> str:
    raw = path.read_bytes()
    if raw.startswith(b"\xff\xfe"):
        return raw[2:].decode("utf-16-le", errors="replace")
    if raw.startswith(b"\xfe\xff"):
        return raw[2:].decode("utf-16-be", errors="replace")
    if b"\x00" in raw[:128]:
        return raw.decode("utf-16-le", errors="replace")
    return raw.decode("utf-8", errors="replace")

overall_ok = False
errors = []

for wdir in whisper_dirs:
    tlogs = []
    for root, _dirs, files in os.walk(wdir):
        for fname in files:
            if fname.startswith("CL.command.") and fname.endswith(".tlog"):
                tlogs.append(pathlib.Path(root) / fname)
    tlogs.sort()
    ninja_file = wdir / "build.ninja"

    if tlogs:
        per_target = {t: [] for t in REQUIRED_TARGETS}
        for tlog in tlogs:
            parts_lower = [p.lower() for p in tlog.parts]
            # Only inspect Release / RelWithDebInfo command logs if config dirs exist.
            if any(cfg in parts_lower for cfg in ("debug",)):
                continue
            text = decode_text(tlog)
            joined_path = "/".join(tlog.parts).lower()
            for req in REQUIRED_TARGETS:
                # Match `<req>.dir` in path (e.g. `ggml-cpu.dir/Release/CL.command.1.tlog`)
                if f"{req}.dir" in joined_path:
                    for line in text.splitlines():
                        s = line.strip()
                        if s and not s.startswith("^"):
                            per_target[req].append((tlog, s))

        missing_targets = [t for t, cmds in per_target.items() if not cmds]
        if missing_targets:
            errors.append(f"{wdir}: missing Release CL.command tlog entries for {missing_targets}")
            continue

        dir_failed = False
        for req, cmds in per_target.items():
            for tlog, cmd in cmds:
                # In MSVC cl.exe, the LAST /O flag wins, and /Od must never appear after /O2
                # (or standalone without /O2). For clean release builds we forbid /Od altogether
                # unless overridden later, and require /O2 or /Ox as the effective flag.
                tokens = re.findall(r"(?:^|(?<=[\s\"]))[/-]O(?:2|x|d|1|s|t)(?=$|[\s\"])", cmd)
                opt_Switches = [tok for tok in tokens if tok.upper() in ("/O2", "-O2", "/OX", "-OX", "/OD", "-OD")]
                if not opt_Switches:
                    errors.append(f"{tlog} ({req}): NO optimization switch (/O2 or /Ox) on cl.exe command line: {cmd[:180]}")
                    dir_failed = True
                    break
                effective = opt_Switches[-1].upper()
                if effective in ("/OD", "-OD") or OD_RE.search(cmd):
                    errors.append(f"{tlog} ({req}): unoptimized /Od detected (switches={opt_Switches}): {cmd[:180]}")
                    dir_failed = True
                    break
        if not dir_failed:
            print(f"PASS (MSBuild tlogs): {wdir} verified /O2|/Ox across {list(REQUIRED_TARGETS)}")
            overall_ok = True

    elif ninja_file.is_file():
        text = decode_text(ninja_file)
        dir_failed = False
        for req in REQUIRED_TARGETS:
            # Find build lines compiling objects for this target
            pattern = re.compile(rf"^build [^\n]*{re.escape(req)}\.dir[^\n]*:(?:.*\n)+?(?=\nbuild |\Z)", re.MULTILINE)
            blocks = pattern.findall(text)
            if not blocks:
                errors.append(f"{ninja_file}: no compile blocks found for target '{req}'")
                dir_failed = True
                continue
            flag_lines = [
                ln for blk in blocks for ln in blk.splitlines()
                if ln.strip().startswith("FLAGS =")
            ]
            if not flag_lines:
                errors.append(f"{ninja_file} ({req}): no FLAGS = lines found")
                dir_failed = True
                continue
            for fl in flag_lines:
                if not OPT_RE.search(fl) or OD_RE.search(fl):
                    errors.append(f"{ninja_file} ({req}): missing /O2|-O2 or contains /Od in '{fl.strip()}'")
                    dir_failed = True
                    break
        if not dir_failed:
            print(f"PASS (Ninja): {ninja_file} verified /O2|-O2 across {list(REQUIRED_TARGETS)}")
            overall_ok = True
    else:
        errors.append(f"{wdir}: neither CL.command.*.tlog nor build.ninja found")

if errors:
    for err in errors:
        emit_fail(err)
    sys.exit(1)

if not overall_ok:
    emit_fail("no valid optimized whisper-rs-sys build artifacts verified")
    sys.exit(1)

print("RESULT: PASS — Windows whisper.cpp release optimization (/O2) verified.")
PY
}

self_test() {
  local tmp py py_tmp
  tmp="$(mktemp -d "${TMPDIR:-/tmp}/kaydence-o2-check.XXXXXX")"
  trap 'rm -rf "$tmp"' RETURN
  py="$(resolve_python)"
  py_tmp="$(to_py_path "$tmp")"

  "$py" - "$py_tmp" <<'PY'
import pathlib, sys

root = pathlib.Path(sys.argv[1])

def write_utf16le_tlog(base: pathlib.Path, flags: str) -> None:
    for sub, name in [
        ("ggml/src/ggml-cpu.dir/Release", "ggml-cpu.c"),
        ("ggml/src/ggml-base.dir/Release", "ggml.c"),
        ("src/whisper.dir/Release", "whisper.cpp"),
    ]:
        d = base / "build/whisper-rs-sys-12345/out/build" / sub
        d.mkdir(parents=True, exist_ok=True)
        content = f"^C:\\src\\{name}\r\n/c /nologo {flags} C:\\src\\{name}\r\n"
        (d / "CL.command.1.tlog").write_bytes(b"\xff\xfe" + content.encode("utf-16-le"))

# Case 1: Broken cmake-0.1.58 default (no /O2) -> MUST FAIL
write_utf16le_tlog(root / "broken-no-o2", "/MD -Brepro -W0 /arch:AVX2")

# Case 2: Explicit /Od present -> MUST FAIL
write_utf16le_tlog(root / "broken-od", "/MD /O2 /Od -Brepro -W0")

# Case 3: Fixed MSBuild UTF-16LE tlog with /O2 -> MUST PASS
write_utf16le_tlog(root / "good-msbuild", "/MD /O2 /Ob2 /DNDEBUG -Brepro -W0 /arch:AVX2")

# Case 4: Fixed Ninja build.ninja with /O2 -> MUST PASS
ninja_dir = root / "good-ninja/build/whisper-rs-sys-67890/out/build"
ninja_dir.mkdir(parents=True, exist_ok=True)
ninja_lines = []
for name in ("ggml-cpu", "ggml-base", "whisper"):
    ninja_lines.append(
        f"build CMakeFiles/{name}.dir/{name}.cpp.obj: CXX_COMPILER__{name}_Release {name}.cpp\n"
        f"  FLAGS = /nologo /MD /O2 /Ob2 /DNDEBUG /utf-8 /EHsc\n"
    )
(ninja_dir / "build.ninja").write_text("\n".join(ninja_lines), encoding="utf-8")
PY

  if run_check "$tmp/broken-no-o2" >/dev/null 2>&1; then
    echo "SELF-TEST FAIL: broken-no-o2 unexpectedly passed" >&2
    exit 1
  fi
  if run_check "$tmp/broken-od" >/dev/null 2>&1; then
    echo "SELF-TEST FAIL: broken-od unexpectedly passed" >&2
    exit 1
  fi
  run_check "$tmp/good-msbuild" >/dev/null
  run_check "$tmp/good-ninja" >/dev/null
  local units="$tmp/current/build/whisper-rs-sys"
  mkdir -p "$units"
  cp -R "$tmp/good-msbuild/build/whisper-rs-sys-12345" "$units/12345"
  run_check "$tmp/current" >/dev/null
  cp -R "$tmp/broken-od/build/whisper-rs-sys-12345" "$units/67890"
  if run_check "$tmp/current" >/dev/null 2>&1; then
    echo "SELF-TEST FAIL: optimized unit masked an unoptimized unit" >&2
    exit 1
  fi
  echo "SELF-TEST PASS: broken UTF-16LE tlogs rejected; optimized MSBuild & Ninja builds verified."
}

if [ "${1:-}" = "--self-test" ]; then
  self_test
  exit 0
fi

if [ $# -ne 1 ]; then
  usage >&2
  exit 64
fi

run_check "$1"
