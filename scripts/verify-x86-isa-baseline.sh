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

if not target.exists():
    print(f"FAIL: path does not exist: {target}", file=sys.stderr)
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

errors = []
checked = 0

if target.is_dir():
    caches = []
    flag_files = []
    for root, _dirs, files in os.walk(target):
        root_path = pathlib.Path(root)
        in_whisper = any(part.startswith("whisper-rs-sys-") for part in root_path.parts)
        for fname in files:
            fpath = root_path / fname
            if fname == "CMakeCache.txt" and (in_whisper or root_path == target):
                caches.append(fpath)
            elif in_whisper and (
                fname in ("flags.make", "build.ninja")
                or (fname.startswith("CL.command.") and fname.endswith(".tlog"))
            ):
                flag_files.append(fpath)
    caches.sort()
    flag_files.sort()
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

elif target.is_file():
    checked += 1
    objdump = shutil.which("llvm-objdump") or shutil.which("objdump")
    if not objdump:
        print("FAIL: neither llvm-objdump nor objdump available to inspect binary ISA", file=sys.stderr)
        sys.exit(2)
    proc = subprocess.run(
        [objdump, "-d", str(target)],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        check=False,
    )
    if proc.returncode != 0:
        print(f"FAIL: {objdump} failed on {target}: {proc.stderr.strip()}", file=sys.stderr)
        sys.exit(2)
    if not allow_avx2:
        avx2_re = re.compile(r"\b(vfmadd\d+\w*|vpermd|vpermps|vpsllvd|vpsrlvd|ymm\d+)\b")
        hit = avx2_re.search(proc.stdout)
        if hit:
            errors.append(f"{target}: found AVX/AVX2/FMA instruction or YMM register '{hit.group(1)}' in portable baseline binary")

if checked == 0:
    top_entries = sorted(p.name for p in target.iterdir())[:20] if target.is_dir() else []
    print(f"FAIL: no whisper-rs-sys CMakeCache/flag artifacts found under {target} (entries={top_entries})", file=sys.stderr)
    sys.exit(2)

if errors:
    for e in errors:
        print(f"FAIL: {e}", file=sys.stderr)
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

  mkdir -p "$tmp/portable/build/whisper-rs-sys-222/out/build"
  cat > "$tmp/portable/build/whisper-rs-sys-222/out/build/CMakeCache.txt" <<'EOF'
GGML_NATIVE:BOOL=OFF
GGML_SSE42:BOOL=ON
GGML_AVX:BOOL=OFF
GGML_AVX2:BOOL=OFF
GGML_FMA:BOOL=OFF
GGML_F16C:BOOL=OFF
GGML_BMI2:BOOL=OFF
GGML_AVX512:BOOL=OFF
EOF
  cat > "$tmp/portable/build/whisper-rs-sys-222/out/build/build.ninja" <<'EOF'
build CMakeFiles/ggml-cpu.dir/ggml-cpu.c.o: C_COMPILER__ggml-cpu_Release ggml-cpu.c
  FLAGS = -O3 -DNDEBUG -msse4.2 -fPIC
EOF

  if verify_target "$tmp/trap" 0 >/dev/null 2>&1; then
    echo "SELF-TEST FAIL: K-21 INS_ENB=ON AVX2 trap unexpectedly passed baseline check" >&2
    exit 1
  fi
  verify_target "$tmp/trap" 1 >/dev/null
  verify_target "$tmp/portable" 0 >/dev/null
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
