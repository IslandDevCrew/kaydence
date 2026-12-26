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
def effective_o2(flags: str) -> bool:
    tokens = [tok[1:] for tok in re.split(r'[\s"]+', flags)
              if re.fullmatch(r'[/-]O[2x1dst]', tok)]
    return bool(tokens) and "Od" not in tokens and tokens[-1] in ("O2", "Ox")


def ninja_objects(text: str):
    # CMake's link statements also mention the objects as inputs. Inspect
    # only a .obj output and its indented bindings, once per source file.
    lines = text.splitlines()
    for i, line in enumerate(lines):
        if not line.startswith("build ") or ".obj:" not in line:
            continue
        output = line[6:].split(".obj:", 1)[0]
        parts = re.split(r"[/\\]", output)
        targets = [t for t in REQUIRED_TARGETS if f"{t}.dir" in parts]
        if not targets:
            continue
        flags = []
        j = i + 1
        while j < len(lines) and lines[j].startswith((" ", "\t")):
            if lines[j].lstrip().startswith("FLAGS ="):
                flags.append(lines[j].split("=", 1)[1])
            j += 1
        for target in targets:
            yield target, output, flags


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
            if fname.lower().startswith("cl.command.") and fname.lower().endswith(".tlog"):
                tlogs.append(pathlib.Path(root) / fname)
    tlogs.sort()
    ninja_file = wdir / "build.ninja"

    if tlogs:
        per_target = {t: [] for t in REQUIRED_TARGETS}
        for tlog in tlogs:
            parts_lower = [p.lower() for p in tlog.relative_to(wdir).parts]
            # Only inspect Release / RelWithDebInfo command logs if config dirs exist.
            if any(cfg in parts_lower for cfg in ("debug",)):
                continue
            text = decode_text(tlog)
            for req in REQUIRED_TARGETS:
                if f"{req}.dir" in parts_lower or f"{req}.tlog" in parts_lower:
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
                if not effective_o2(cmd):
                    errors.append(f"{tlog} ({req}): missing or overridden /O2 or /Ox: {cmd[:180]}")
                    dir_failed = True
                    break
        if not dir_failed:
            print(f"PASS (MSBuild tlogs): {wdir} verified /O2|/Ox across {list(REQUIRED_TARGETS)}")
            overall_ok = True

    # A cached MSBuild run can leave tlogs in the Ninja build directory.
    # Require every available source of evidence to agree.
    if ninja_file.is_file():
        counts = dict.fromkeys(REQUIRED_TARGETS, 0)
        dir_failed = False
        for req, obj, flags in ninja_objects(decode_text(ninja_file)):
            counts[req] += 1
            if len(flags) != 1 or "$" in flags[0] or not effective_o2(flags[0]):
                errors.append(f"{ninja_file}: {obj}.obj missing or unoptimized FLAGS: {str(flags)[:180]}")
                dir_failed = True
        for req, count in counts.items():
            if not count:
                errors.append(f"{ninja_file}: no compile blocks found for target '{req}'")
                dir_failed = True
        if not dir_failed:
            print(f"PASS (Ninja): {ninja_file} verified /O2 or /Ox on all objects {counts}")
            overall_ok = True
    elif not tlogs:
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
        ("src/Release/whisper.tlog", "whisper.cpp"),
    ]:
        d = base / "build/whisper-rs-sys-12345/out/build" / sub
        d.mkdir(parents=True, exist_ok=True)
        content = f"^C:\\src\\{name}\r\n/c /nologo {flags} C:\\src\\{name}\r\n"
        (d / ("cl.command.1.tlog" if name == "whisper.cpp" else "CL.command.1.tlog")).write_bytes(b"\xff\xfe" + content.encode("utf-16-le"))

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
link = "build whisper.lib: CXX_STATIC_LIBRARY_LINKER CMakeFiles/whisper.dir/whisper.cpp.obj\n  FLAGS = /O2\n"
extra = "build src/CMakeFiles/whisper.dir/more.cpp.obj: CXX_COMPILER more.cpp\n"
base = "\n# CMake generated object rules\n\n".join(ninja_lines)
(ninja_dir / "build.ninja").write_text(base + "\n" + extra + "  FLAGS = -Ox\n" + link, encoding="utf-8")
for name, content in {
    "broken-no-flags": base + extra + link,
    "broken-override": base + extra + "  FLAGS = /O2 /O1\n" + link,
    "broken-continued": base + extra + "  FLAGS = /O2 $\n    /Od\n" + link,
    "broken-variable": base + extra + "  FLAGS = /O2 $overrides\n" + link,
    "broken-duplicate": base + extra + "  FLAGS = /O2\n  FLAGS = /Od\n" + link,
    "broken-link-only": base.replace("whisper.dir", "notwhisper.dir") + link,
    "broken-hidden": base + extra + "  FLAGS = /Od /O2\n" + link,
}.items():
    d = root / name / "build/whisper-rs-sys/other/out/build"
    d.mkdir(parents=True, exist_ok=True)
    (d / "build.ninja").write_text(content, encoding="utf-8")
write_utf16le_tlog(root / "broken-msbuild-override", "/O2 /O1")
mixed = root / "broken-stale-tlogs"
write_utf16le_tlog(mixed, "/MD /O2")
(mixed / "build/whisper-rs-sys-12345/out/build/build.ninja").write_text(
    base.replace("/O2", "/Od"), encoding="utf-8"
)
PY

  local bad
  for bad in "$tmp"/broken-*; do
    if run_check "$bad" >/dev/null 2>&1; then
      echo "SELF-TEST FAIL: $bad unexpectedly passed" >&2
      exit 1
    fi
  done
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
