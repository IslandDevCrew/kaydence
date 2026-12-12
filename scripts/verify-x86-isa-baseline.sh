#!/usr/bin/env bash
# verify-x86-isa-baseline.sh — K-21 x86_64 portable ISA baseline guard.
#
# Prevents the silent `GGML_NATIVE=OFF` -> `INS_ENB=ON` trap in
# `whisper-rs-sys-0.15.0/whisper.cpp/ggml/CMakeLists.txt:138-163`, where setting
# `GGML_NATIVE=OFF` alone still forces `GGML_AVX2=ON`, `GGML_FMA=ON`,
# `GGML_F16C=ON`, and `GGML_BMI2=ON` into static `libggml-cpu` — crashing
# pre-Haswell and non-AVX2 x86_64 CPUs with SIGILL (`0xC000001D`).
#
# Usage:
#   bash scripts/verify-x86-isa-baseline.sh --print-cmake-env
#   bash scripts/verify-x86-isa-baseline.sh <target-dir-or-binary> [--allow-avx2]
#   bash scripts/verify-x86-isa-baseline.sh --self-test
set -euo pipefail

PORTABLE_ENV='GGML_NATIVE=OFF GGML_AVX=OFF GGML_AVX2=OFF GGML_BMI2=OFF GGML_FMA=OFF GGML_F16C=OFF GGML_AVX_VNNI=OFF GGML_AVX512=OFF GGML_AVX512_VBMI=OFF GGML_AVX512_VNNI=OFF GGML_AVX512_BF16=OFF'

usage() {
  cat <<EOF
usage:
  bash scripts/verify-x86-isa-baseline.sh --print-cmake-env
  bash scripts/verify-x86-isa-baseline.sh <target-dir-or-binary> [--allow-avx2]
  bash scripts/verify-x86-isa-baseline.sh --self-test

Portable x86_64 baseline CMake flags (SSE4.2 / non-AVX2 safe, zero SIGILL):
  $PORTABLE_ENV
EOF
}

case "${1:-}" in
  -h|--help)
    usage
    exit 0
    ;;
  --print-cmake-env)
    echo "$PORTABLE_ENV"
    exit 0
    ;;
esac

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

verify_target() {
  local target_path="$1"
  local allow_avx2="${2:-0}"
  local py py_target
  py="$(resolve_python)"
  py_target="$(to_py_path "$target_path")"
  "$py" - "$py_target" "$allow_avx2" <<'PY'
import os, pathlib, re, shutil, subprocess, sys

target = pathlib.Path(sys.argv[1])
allow_avx2 = sys.argv[2] == "1"
in_gha = os.environ.get("GITHUB_ACTIONS") == "true"

def emit_fail(msg: str) -> None:
    print(f"FAIL: {msg}", file=sys.stderr)
    if in_gha:
        print(f"::error::{msg}", file=sys.stdout)

if not target.exists():
    emit_fail(f"path does not exist: {target} (cwd={os.getcwd()})")
    sys.exit(2)

FORBIDDEN_CACHE_ALWAYS = ("GGML_NATIVE:BOOL=ON",)
FORBIDDEN_CACHE_BASELINE = (
    "GGML_AVX:BOOL=ON",
    "GGML_AVX2:BOOL=ON",
    "GGML_BMI2:BOOL=ON",
    "GGML_FMA:BOOL=ON",
    "GGML_F16C:BOOL=ON",
    "GGML_AVX_VNNI:BOOL=ON",
    "GGML_AVX512:BOOL=ON",
    "GGML_AVX512_VBMI:BOOL=ON",
    "GGML_AVX512_VNNI:BOOL=ON",
    "GGML_AVX512_BF16:BOOL=ON",
)
FORBIDDEN_FLAG_RE = re.compile(
    r"(?:^|[\s\"])(-mavx2|-mavx512\S*|-mfma|-mf16c|-mbmi2|-march=native|/arch:AVX2|/arch:AVX512)(?=$|[\s\"])"
)
NATIVE_FLAG_RE = re.compile(r"(?:^|[\s\"])(-march=native)(?=$|[\s\"])")
AVX2_INSN_RE = re.compile(r"\b(vfmadd\d+\w*|vpermd|vpermps|vpsllvd|vpsrlvd|ymm\d+|zmm\d+)\b")

errors = []
checked = 0

def scan_dir(scan_root: pathlib.Path):
    found_caches = []
    found_flags = []
    found_archives = []
    for root, _dirs, files in os.walk(scan_root):
        root_path = pathlib.Path(root)
        # Cargo 1.100+ puts the unit ID one level below the package name.
        in_whisper = any(
            part == "whisper-rs-sys" or part.startswith("whisper-rs-sys-")
            for part in root_path.parts
        )
        for fname in files:
            fpath = root_path / fname
            if fname == "CMakeCache.txt" and (in_whisper or root_path == scan_root):
                found_caches.append(fpath)
            elif in_whisper and (
                fname in ("flags.make", "build.ninja")
                or (fname.startswith("CL.command.") and fname.endswith(".tlog"))
            ):
                found_flags.append(fpath)
            elif in_whisper and fname in ("libggml-cpu.a", "ggml-cpu.lib", "libwhisper.a"):
                found_archives.append(fpath)
    found_caches.sort()
    found_flags.sort()
    found_archives.sort()
    return found_caches, found_flags, found_archives

def check_objdump_file(bin_path: pathlib.Path) -> None:
    objdump = shutil.which("llvm-objdump") or shutil.which("objdump")
    if not objdump:
        emit_fail("neither llvm-objdump nor objdump available to inspect binary ISA")
        sys.exit(2)
    proc = subprocess.run(
        [objdump, "-d", str(bin_path)],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        check=False,
    )
    if proc.returncode != 0:
        emit_fail(f"{objdump} failed on {bin_path}: {proc.stderr.strip()}")
        sys.exit(2)
    if not allow_avx2:
        hit = AVX2_INSN_RE.search(proc.stdout)
        if hit:
            errors.append(
                f"{bin_path}: found AVX/AVX2/FMA/AVX-512 instruction or vector register "
                f"'{hit.group(1)}' in portable baseline build"
            )

if target.is_dir():
    search_roots = [target]
    env_target = os.environ.get("CARGO_TARGET_DIR")
    if env_target:
        p = pathlib.Path(env_target)
        if p.is_dir() and p.resolve() != target.resolve():
            search_roots.append(p)
    nested_tauri_target = pathlib.Path("apps/desktop/src-tauri/target")
    if nested_tauri_target.is_dir() and nested_tauri_target.resolve() not in {r.resolve() for r in search_roots}:
        search_roots.append(nested_tauri_target)

    caches = []
    flag_files = []
    archives = []
    for root in search_roots:
        c, f, a = scan_dir(root)
        caches.extend(c)
        flag_files.extend(f)
        archives.extend(a)
        if caches or flag_files or archives:
            break

    for cache in caches:
        checked += 1
        text = cache.read_text(encoding="utf-8", errors="replace")
        for needle in FORBIDDEN_CACHE_ALWAYS:
            if needle in text:
                errors.append(f"{cache}: forbidden host-coupled setting '{needle}'")
        if not allow_avx2:
            for needle in FORBIDDEN_CACHE_BASELINE:
                if needle in text:
                    errors.append(
                        f"{cache}: non-portable x86_64 SIMD setting '{needle}' "
                        f"(K-21 INS_ENB=ON trap; pass portable GGML_*=OFF flags or --allow-avx2 for explicit x86-64-v3 SKUs)"
                    )

    for ff in flag_files:
        checked += 1
        raw = ff.read_bytes()
        if raw.startswith(b"\xff\xfe") or b"\x00" in raw[:128]:
            text = raw.decode("utf-16-le", errors="replace")
        else:
            text = raw.decode("utf-8", errors="replace")
        if NATIVE_FLAG_RE.search(text):
            errors.append(f"{ff}: forbidden -march=native detected")
        if not allow_avx2:
            m = FORBIDDEN_FLAG_RE.search(text)
            if m:
                errors.append(f"{ff}: forbidden AVX2/FMA/AVX-512 compiler flag '{m.group(1)}' in portable baseline build")

    if checked == 0 and archives:
        for arc in archives:
            checked += 1
            check_objdump_file(arc)

elif target.is_file():
    checked += 1
    check_objdump_file(target)

if checked == 0:
    top_entries = sorted(p.name for p in target.iterdir())[:20] if target.is_dir() else []
    rel_dir = target / "release"
    rel_entries = sorted(p.name for p in rel_dir.iterdir())[:20] if rel_dir.is_dir() else []
    build_dir = rel_dir / "build"
    whisper_dirs = sorted(p.name for p in build_dir.iterdir() if "whisper" in p.name.lower()) if build_dir.is_dir() else []
    build_count = sum(1 for _ in build_dir.iterdir()) if build_dir.is_dir() else 0
    bin_path = rel_dir / "kaydence"
    has_whisper_str = False
    if bin_path.is_file():
        try:
            data = bin_path.read_bytes()
            has_whisper_str = (b"whisper_init" in data) or (b"ggml_cpu" in data)
        except OSError:
            pass
    emit_fail(
        f"no whisper-rs-sys CMakeCache/flag/archive artifacts found under {target} "
        f"(cwd={os.getcwd()}, CARGO_TARGET_DIR={os.environ.get('CARGO_TARGET_DIR', '')}, "
        f"entries={top_entries}, release={rel_entries}, build_count={build_count}, "
        f"whisper_dirs={whisper_dirs}, bin_has_whisper={has_whisper_str})"
    )
    sys.exit(2)

if errors:
    for e in errors:
        emit_fail(e)
    sys.exit(1)

mode = "x86-64-v3 (AVX2 explicitly allowed)" if allow_avx2 else "portable x86_64 baseline (zero AVX2/FMA/AVX-512)"
print(f"RESULT: PASS — verified {checked} artifact(s) for {mode}.")
PY
}

self_test() {
  local tmp
  tmp="$(mktemp -d "${TMPDIR:-/tmp}/kaydence-isa-check.XXXXXX")"
  trap 'rm -rf "$tmp"' RETURN

  mkdir -p "$tmp/trap/build/whisper-rs-sys-111/out/build"
  cat > "$tmp/trap/build/whisper-rs-sys-111/out/build/CMakeCache.txt" <<'EOF'
GGML_NATIVE:BOOL=OFF
GGML_SSE42:BOOL=ON
GGML_AVX:BOOL=ON
GGML_AVX2:BOOL=ON
GGML_FMA:BOOL=ON
GGML_F16C:BOOL=ON
GGML_BMI2:BOOL=ON
EOF

  mkdir -p "$tmp/portable/release/build/whisper-rs-sys-222/out/build/ggml/src/CMakeFiles/ggml-cpu.dir"
  cat > "$tmp/portable/release/build/whisper-rs-sys-222/out/build/CMakeCache.txt" <<'EOF'
GGML_NATIVE:BOOL=OFF
GGML_SSE42:BOOL=ON
GGML_AVX:BOOL=OFF
GGML_AVX2:BOOL=OFF
GGML_FMA:BOOL=OFF
GGML_F16C:BOOL=OFF
GGML_BMI2:BOOL=OFF
GGML_AVX512:BOOL=OFF
EOF
  cat > "$tmp/portable/release/build/whisper-rs-sys-222/out/build/ggml/src/CMakeFiles/ggml-cpu.dir/flags.make" <<'EOF'
C_FLAGS = -O3 -DNDEBUG -msse4.2 -fPIC
EOF
  cat > "$tmp/portable/release/build/whisper-rs-sys-222/out/build/build.ninja" <<'EOF'
build CMakeFiles/ggml-cpu.dir/ggml-cpu.c.o: C_COMPILER__ggml-cpu_Release ggml-cpu.c
  FLAGS = -O3 -DNDEBUG -msse4.2 -fPIC
EOF

  if verify_target "$tmp/trap" 0 >/dev/null 2>&1; then
    echo "SELF-TEST FAIL: K-21 INS_ENB=ON AVX2 trap unexpectedly passed baseline check" >&2
    exit 1
  fi
  verify_target "$tmp/trap" 1 >/dev/null
  verify_target "$tmp/portable" 0 >/dev/null
  (cd "$tmp" && verify_target "portable" 0 >/dev/null)
  local units="$tmp/current/release/build/whisper-rs-sys"
  mkdir -p "$units"
  cp -R "$tmp/portable/release/build/whisper-rs-sys-222" "$units/222"
  verify_target "$tmp/current" 0 >/dev/null
  cp -R "$tmp/trap/build/whisper-rs-sys-111" "$units/111"
  if verify_target "$tmp/current" 0 >/dev/null 2>&1; then
    echo "SELF-TEST FAIL: portable unit masked a non-portable unit" >&2
    exit 1
  fi
  echo "SELF-TEST PASS: K-21 INS_ENB=ON AVX2 trap caught; explicit --allow-avx2 and portable baseline passed."
}

if [ "${1:-}" = "--self-test" ]; then
  self_test
  exit 0
fi

if [ $# -lt 1 ] || [ $# -gt 2 ]; then
  usage >&2
  exit 64
fi

allow_avx2=0
if [ "${2:-}" = "--allow-avx2" ]; then
  allow_avx2=1
elif [ -n "${2:-}" ]; then
  usage >&2
  exit 64
fi

verify_target "$1" "$allow_avx2"
