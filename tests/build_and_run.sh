#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
TMP_DIR="$(mktemp -d "${TMPDIR:-/tmp}/kaydence-run-test.XXXXXX")"

cleanup() {
  rm -rf "$TMP_DIR"
}
trap cleanup EXIT

mkdir -p "$TMP_DIR/bin"

cat >"$TMP_DIR/bin/uname" <<'SCRIPT'
#!/usr/bin/env bash
echo "$FAKE_OS"
SCRIPT

cat >"$TMP_DIR/bin/rustc" <<'SCRIPT'
#!/usr/bin/env bash
echo rustc >> "$FAKE_TRACE"
if [ "${FAKE_GUARD_ONLY:-0}" = 1 ]; then exit 45; fi
printf 'host: %s\r\n' "$FAKE_RUST_HOST"
SCRIPT

cat >"$TMP_DIR/bin/cargo" <<'SCRIPT'
#!/usr/bin/env bash
set -euo pipefail
echo cargo >> "$FAKE_TRACE"

if [ "${1:-}" = "clean" ]; then
  printf 'GGML_NATIVE=%s\nGGML_CPU_ARM_ARCH=%s\n%s\n' \
    "${GGML_NATIVE:-}" "${GGML_CPU_ARM_ARCH:-}" "$*" >"$FAKE_CARGO_CLEAN_MARKER"
  exit 0
fi

if [ "${1:-}" = "build" ]; then
  profile="debug"
  for argument in "$@"; do
    if [ "$argument" = "--release" ]; then
      profile="release"
    fi
  done
  {
    env | grep -E '^(GGML_[A-Z0-9_]+|CMAKE_C(XX)?_FLAGS_RELEASE|MSYS2_ENV_CONV_EXCL)='
    printf '%s\n' "$*"
  } >"$FAKE_CARGO_MARKER"
  mkdir -p "$CARGO_TARGET_DIR/$profile"
  binary="$CARGO_TARGET_DIR/$profile/kaydence"
  if [[ "$FAKE_RUST_HOST" == *-windows-* ]]; then binary="$binary.exe"; fi
  cat >"$binary" <<'APP'
#!/usr/bin/env bash
echo launched >> "$FAKE_TRACE"
echo "$$" > "$FAKE_APP_PID_FILE.owner"
if [ "$FAKE_APP_BEHAVIOR" = live ]; then exec /bin/sleep 15; fi
exit 17
APP
  chmod +x "$binary"
  exit 0
fi

exit 17
SCRIPT

cat >"$TMP_DIR/bin/pnpm" <<'SCRIPT'
#!/usr/bin/env bash
echo pnpm >> "$FAKE_TRACE"
exit 0
SCRIPT

cat >"$TMP_DIR/bin/pkill" <<'SCRIPT'
#!/usr/bin/env bash
echo pkill >> "$FAKE_TRACE"
exit 1
SCRIPT

cat >"$TMP_DIR/bin/codesign" <<'SCRIPT'
#!/usr/bin/env bash
set -euo pipefail
printf '%s\n' "$*" >"$FAKE_CODESIGN_MARKER"
if [ "${FAKE_SIGN_FAILURE:-0}" = 1 ]; then exit 42; fi
SCRIPT

cat >"$TMP_DIR/bin/open" <<'SCRIPT'
#!/usr/bin/env bash
set -euo pipefail
echo open >> "$FAKE_TRACE"

app_bundle=""
for argument in "$@"; do
  case "$argument" in
    *.app) app_bundle="$argument" ;;
  esac
done

if [ -z "$app_bundle" ]; then
  exit 18
fi

nohup "$app_bundle/Contents/MacOS/kaydence" </dev/null >/dev/null 2>"$FAKE_APP_PID_FILE.stderr" &
child=$!
echo "$child" > "$FAKE_APP_PID_FILE"
if [ "$FAKE_APP_BEHAVIOR" = crash ]; then
  # Simulate a successful LaunchServices handoff to an app that exits
  # immediately. Reap the mock so a slow filesystem cannot fake liveness.
  wait "$child" || true
  rm -f "$FAKE_APP_PID_FILE"
  exit 0
fi
SCRIPT

cat >"$TMP_DIR/bin/pgrep" <<'SCRIPT'
#!/usr/bin/env bash
set -euo pipefail

if [ "$*" != "-ix kaydence" ]; then
  exit 19
fi

echo pgrep >> "$FAKE_TRACE"
if [ "${FAKE_PROBE_ERROR:-0}" = 1 ]; then exit 2; fi
if [ -n "${FAKE_OLD_PID:-}" ] && [ -e "${FAKE_VISIBLE_AFTER:-$FAKE_TRACE}" ]; then
  echo "$FAKE_OLD_PID"
  exit 0
fi
if [ -f "$FAKE_APP_PID_FILE" ]; then
  pid="$(cat "$FAKE_APP_PID_FILE")"
  if kill -0 "$pid" >/dev/null 2>&1; then
    echo "found $pid" >> "$FAKE_TRACE"
    echo "$pid"
    exit 0
  fi
fi
exit 1
SCRIPT

cat >"$TMP_DIR/bin/powershell.exe" <<'SCRIPT'
#!/usr/bin/env bash
set -euo pipefail
[[ "$*" == *"GetProcessesByName('kaydence').Length" ]] || exit 19
echo powershell >> "$FAKE_TRACE"
if [ "${FAKE_PROBE_ERROR:-0}" = 1 ]; then exit 1; fi
if [ -n "${FAKE_OLD_PID:-}" ] && [ -e "${FAKE_VISIBLE_AFTER:-$FAKE_TRACE}" ]; then
  printf '1\r\n'
else
  printf '0\r\n'
fi
SCRIPT

cat >"$TMP_DIR/bin/sleep" <<'SCRIPT'
#!/usr/bin/env bash
# Synchronize with the fixture instead of betting on a 100 ms cold start.
if [ "${1:-}" = "$KAYDENCE_VERIFY_DELAY_SECONDS" ]; then
  for _ in {1..200}; do
    if [ -s "$FAKE_APP_PID_FILE.owner" ]; then
      if [ "$FAKE_APP_BEHAVIOR" = live ] ||
          ! kill -0 "$(cat "$FAKE_APP_PID_FILE.owner")" 2>/dev/null; then
        exit 0
      fi
    fi
    /bin/sleep 0.02
  done
  echo "FAIL: timed out waiting for the $FAKE_APP_BEHAVIOR fixture" >&2
  exit 1
fi
/bin/sleep "$@"
SCRIPT

chmod +x "$TMP_DIR/bin/"*

launcher="$ROOT_DIR/script/build_and_run.sh"
run_mock() {
  local behavior="$1" platform="$2" host="$3"
  shift 3
  # Isolate compiler overrides, app paths and logs from the operator's environment.
  env -i PATH="$TMP_DIR/bin:/usr/bin:/bin" TMPDIR="$TMP_DIR" \
    FAKE_OS="$platform" FAKE_RUST_HOST="$host" FAKE_TRACE="$TMP_DIR/trace-$behavior" \
    CARGO_TARGET_DIR="$TMP_DIR/target-$behavior" \
    FAKE_APP_BEHAVIOR="$behavior" \
    FAKE_APP_PID_FILE="$TMP_DIR/pid-$behavior" \
    FAKE_CARGO_MARKER="$TMP_DIR/cargo-$behavior" \
    FAKE_CARGO_CLEAN_MARKER="$TMP_DIR/cargo-clean-$behavior" \
    FAKE_CODESIGN_MARKER="$TMP_DIR/codesign-$behavior" \
    KAYDENCE_CODESIGN_BIN="$TMP_DIR/bin/codesign" \
    KAYDENCE_OPEN_BIN="$TMP_DIR/bin/open" \
    KAYDENCE_VERIFY_DELAY_SECONDS="0.1" \
    "$@"
}

run_verify() {
  local behavior="$1" status=0 platform="${2:-Darwin}" host="${3:-aarch64-apple-darwin}"
  rm -f "$TMP_DIR/pid-$behavior" "$TMP_DIR/pid-$behavior.owner" "$TMP_DIR/trace-$behavior"
  run_mock "$behavior" "$platform" "$host" \
    GGML_CPU_ARM_ARCH="${4:-}" "$launcher" --verify \
    >"$TMP_DIR/$behavior.log" 2>&1 || status=$?
  printf '%s' "$status"
}

assert_rejected() {
  local status=0
  run_mock invalid Linux x86_64-unknown-linux-gnu "$launcher" "$@" \
    >"$TMP_DIR/invalid.log" 2>&1 || status=$?
  if [ "$status" -ne 2 ] || [ -e "$TMP_DIR/trace-invalid" ] || [ -e "$TMP_DIR/target-invalid" ]; then
    echo "FAIL: invalid invocation ran a tool or returned the wrong status: $*" >&2
    exit 1
  fi
}
assert_rejected --unknown
assert_rejected ""
assert_rejected --build extra

# A failed preflight must not reach the compiler, launch tools, or log file.
# Keep the mock compiler disabled here even if the guard regresses.
assert_preflight() {
  local platform="$1" host="$2" error="$3" probe=pgrep status=0
  shift 3
  local name="guard-$platform-$error-${1-default}" expected="already running"
  if [ "$platform" = MINGW64_NT ]; then probe=powershell; fi
  if [ "$error" = 1 ]; then expected="Could not check"; fi
  run_mock "$name" "$platform" "$host" FAKE_GUARD_ONLY=1 FAKE_OLD_PID="$$" \
    FAKE_PROBE_ERROR="$error" "$launcher" "$@" >"$TMP_DIR/$name.log" 2>&1 || status=$?
  if [ "$status" -ne 1 ] || ! grep -Fq "$expected" "$TMP_DIR/$name.log" ||
      [ "$(cat "$TMP_DIR/trace-$name")" != "$probe" ] || [ -e "$TMP_DIR/target-$name" ] ||
      [ -e "$TMP_DIR/kaydence-tauri.log" ]; then
    echo "FAIL: $name did not stop safely before the build" >&2
    cat "$TMP_DIR/$name.log" >&2
    exit 1
  fi
}
assert_preflight Darwin aarch64-apple-darwin 0
for mode in run --debug debug --logs logs --telemetry telemetry --verify verify; do
  assert_preflight Darwin aarch64-apple-darwin 0 "$mode"
done
assert_preflight Linux x86_64-unknown-linux-gnu 0 --verify
assert_preflight MINGW64_NT x86_64-pc-windows-msvc 0 --verify
assert_preflight Linux x86_64-unknown-linux-gnu 1 run
assert_preflight MINGW64_NT x86_64-pc-windows-msvc 1 run

assert_late_start() {
  local platform="$1" host="$2" name="race-$1" status=0
  run_mock "$name" "$platform" "$host" FAKE_OLD_PID="$$" \
    FAKE_VISIBLE_AFTER="$TMP_DIR/cargo-$name" "$launcher" --verify \
    >"$TMP_DIR/$name.log" 2>&1 || status=$?
  if [ "$status" -ne 1 ] || ! grep -Fq 'already running' "$TMP_DIR/$name.log" ||
      [ ! -s "$TMP_DIR/cargo-$name" ] || grep -Eq '^(open|launched)$' "$TMP_DIR/trace-$name" ||
      [ -e "$TMP_DIR/kaydence-tauri.log" ]; then
    echo "FAIL: $platform missed a process that started during build" >&2
    exit 1
  fi
}
assert_late_start Darwin aarch64-apple-darwin
assert_late_start Linux x86_64-unknown-linux-gnu
assert_late_start MINGW64_NT x86_64-pc-windows-msvc

assert_portable() {
  local key
  for key in NATIVE AVX AVX2 BMI2 FMA F16C AVX_VNNI AVX512 AVX512_VBMI AVX512_VNNI AVX512_BF16; do
    if ! grep -qx "GGML_$key=OFF" "$TMP_DIR/cargo-$1"; then
      echo "FAIL: $1 omitted GGML_$key=OFF" >&2
      exit 1
    fi
  done
}

run_mock linux Linux x86_64-unknown-linux-gnu FAKE_OLD_PID="$$" "$launcher" build
run_mock windows MINGW64_NT x86_64-pc-windows-msvc FAKE_OLD_PID="$$" "$launcher" --build
run_mock arm Darwin aarch64-apple-darwin FAKE_OLD_PID="$$" "$launcher" --build
run_mock tuned Linux x86_64-unknown-linux-gnu GGML_AVX2=ON "$launcher" --build
run_mock debug MINGW64_NT x86_64-pc-windows-msvc KAYDENCE_BUILD_PROFILE=debug "$launcher" build
for build in linux windows arm tuned debug; do
  if grep -Eq '^(open|launched|pkill|pgrep|powershell)$' "$TMP_DIR/trace-$build"; then
    echo "FAIL: $build build-only mode touched an app process" >&2
    exit 1
  fi
done
assert_portable linux
assert_portable windows
grep -qx 'GGML_AVX2=ON' "$TMP_DIR/cargo-tuned"
grep -qx 'GGML_NATIVE=OFF' "$TMP_DIR/cargo-arm"
grep -q -- '--features custom-protocol,asr-whisper-metal ' "$TMP_DIR/cargo-arm"
for build in linux windows; do
  grep -q -- '--features custom-protocol,asr-whisper ' "$TMP_DIR/cargo-$build"
done
if grep -q '^GGML_AVX' "$TMP_DIR/cargo-arm" ||
    grep -q '^CMAKE_C.*_FLAGS_RELEASE=' "$TMP_DIR/cargo-linux" "$TMP_DIR/cargo-arm" "$TMP_DIR/cargo-debug"; then
  echo "FAIL: platform-specific flags leaked across architectures or profiles" >&2
  exit 1
fi
grep -qx 'CMAKE_C_FLAGS_RELEASE=/nologo /MD /O2 /Ob2 /DNDEBUG /Brepro /W0' "$TMP_DIR/cargo-windows"
grep -qx 'CMAKE_CXX_FLAGS_RELEASE=/nologo /MD /O2 /Ob2 /DNDEBUG /utf-8 /EHsc /Brepro /W0' "$TMP_DIR/cargo-windows"

# A build-only invocation may use a fresh target, but may not overwrite an
# executable that might belong to a running copy.
assert_protected_output() {
  local name="$1" platform="$2" host="$3" status=0
  shift 3
  run_mock "$name" "$platform" "$host" FAKE_OLD_PID="$$" "$@" "$launcher" build \
    >"$TMP_DIR/$name.log" 2>&1 || status=$?
  if [ "$status" -ne 1 ] || ! grep -Fq 'already running' "$TMP_DIR/$name.log" ||
      grep -Eq '^(pnpm|cargo|open|launched)$' "$TMP_DIR/trace-$name"; then
    echo "FAIL: build-only attempted to overwrite a live $platform output" >&2
    exit 1
  fi
}
assert_protected_output existing-linux Linux x86_64-unknown-linux-gnu CARGO_TARGET_DIR="$TMP_DIR/target-linux"
assert_protected_output existing-win MINGW64_NT x86_64-pc-windows-msvc CARGO_TARGET_DIR="$TMP_DIR/target-windows"

custom_bundle="$TMP_DIR/custom path/Private evaluation.app"
mkdir -p "$custom_bundle"
build_custom_bundle() {
  run_mock "$1" Darwin aarch64-apple-darwin KAYDENCE_APP_BUNDLE_DIR="$2" \
    FAKE_SIGN_FAILURE="${3:-0}" "$launcher" build
}
build_custom_bundle custom "$custom_bundle/"
test -x "$custom_bundle/Contents/MacOS/kaydence"
mkdir "$custom_bundle/Contents/_CodeSignature"
echo original > "$custom_bundle/Contents/_CodeSignature/CodeResources"
assert_protected_output existing-mac Darwin aarch64-apple-darwin KAYDENCE_APP_BUNDLE_DIR="$custom_bundle"
race_status=0
run_mock signing-race Darwin aarch64-apple-darwin KAYDENCE_APP_BUNDLE_DIR="$custom_bundle" \
  FAKE_OLD_PID="$$" FAKE_VISIBLE_AFTER="$TMP_DIR/codesign-signing-race" "$launcher" --verify \
  >"$TMP_DIR/signing-race.log" 2>&1 || race_status=$?
if [ "$race_status" -ne 1 ] || ! grep -Fq 'already running' "$TMP_DIR/signing-race.log" ||
    [ ! -s "$TMP_DIR/codesign-signing-race" ] || grep -Eq '^(open|launched)$' "$TMP_DIR/trace-signing-race"; then
  echo "FAIL: launcher missed a running app before bundle replacement" >&2
  exit 1
fi
grep -qx original "$custom_bundle/Contents/_CodeSignature/CodeResources"
if build_custom_bundle failed-sign "$custom_bundle" 1; then
  echo "FAIL: accepted a failed bundle signature" >&2
  exit 1
fi
grep -qx original "$custom_bundle/Contents/_CodeSignature/CodeResources"
build_custom_bundle rebuilt "$custom_bundle"
test ! -e "$custom_bundle/Contents/_CodeSignature/CodeResources"
test -x "$custom_bundle/Contents/MacOS/kaydence"

refuse_bundle() {
  local status=0
  build_custom_bundle refused "$1" >"$TMP_DIR/refused.log" 2>&1 || status=$?
  if [ "$status" != 2 ] || [ -e "$TMP_DIR/cargo-refused" ]; then
    echo "FAIL: unsafe bundle destination reached the build: $1" >&2
    exit 1
  fi
}
mkdir "$TMP_DIR/other.app"
echo preserve > "$TMP_DIR/other.app/notes"
ln -s "$custom_bundle" "$TMP_DIR/link.app"
refuse_bundle "$TMP_DIR/custom path"
refuse_bundle "$TMP_DIR/other.app"
refuse_bundle "$TMP_DIR/link.app/"
ln -s "$TMP_DIR/other.app/notes" "$custom_bundle/Contents/Resources/.unexpected"
refuse_bundle "$custom_bundle"
test -L "$custom_bundle/Contents/Resources/.unexpected"
grep -qx preserve "$TMP_DIR/other.app/notes"

# Exercise the package's build function in a disposable source tree. Never
# run prepare, makepkg or a real package manager, and never write to repo target/.
mkdir -p "$TMP_DIR/arch/kaydence/scripts"
cp "$ROOT_DIR/scripts/verify-x86-isa-baseline.sh" "$TMP_DIR/arch/kaydence/scripts/"
(
  cd "$TMP_DIR/arch"
  # The nested shell receives the PKGBUILD path in its own $1.
  # shellcheck disable=SC2016
  run_mock arch Linux x86_64-unknown-linux-gnu CARCH=x86_64 GGML_AVX2=ON \
    bash -eu -c 'source "$1"; build' _ "$ROOT_DIR/apps/desktop/linux/arch/PKGBUILD"
)
assert_portable arch

assert_crash() {
  local status
  status="$(run_verify crash "$1" "$2")"
  if [ "$status" -ne 1 ] || ! grep -qx launched "$TMP_DIR/trace-crash" ||
      ! grep -Fq "$3" "$TMP_DIR/crash.log"; then
    echo "FAIL: $1 --verify did not detect the fixture's immediate exit" >&2
    cat "$TMP_DIR/crash.log" >&2
    exit 1
  fi
}
assert_crash Darwin aarch64-apple-darwin 'did not remain running'
assert_crash Linux x86_64-unknown-linux-gnu 'exited before verification (status 17)'
assert_crash MINGW64_NT x86_64-pc-windows-msvc 'exited before verification (status 17)'

live_status="$(run_verify live)"
if [ "$live_status" -ne 0 ]; then
  echo "FAIL: --verify rejected a running Kaydence child process" >&2
  cat "$TMP_DIR/live.log" >&2
  cat "$TMP_DIR/trace-live" >&2
  exit 1
fi

if ! grep -q '^GGML_NATIVE=OFF$' "$TMP_DIR/cargo-live"; then
  echo "FAIL: release run path did not disable build-host-specific whisper.cpp tuning" >&2
  exit 1
fi
if ! grep -q -- '-p whisper-rs-sys' "$TMP_DIR/cargo-clean-live"; then
  echo "FAIL: release run path did not invalidate an unstamped whisper.cpp build" >&2
  exit 1
fi
if ! grep -q -- '--release' "$TMP_DIR/cargo-clean-live"; then
  echo "FAIL: release run path invalidated the wrong Cargo profile" >&2
  exit 1
fi

app_bundle="$TMP_DIR/target-live/release/Kaydence.app"
if ! grep -q -- '--release' "$TMP_DIR/cargo-live"; then
  echo "FAIL: macOS run path did not build the self-contained release profile" >&2
  exit 1
fi
if ! grep -q -- '--features custom-protocol,asr-whisper-metal' "$TMP_DIR/cargo-live"; then
  echo "FAIL: macOS run path did not enable Tauri's embedded custom protocol" >&2
  exit 1
fi
if [ ! -x "$app_bundle/Contents/MacOS/kaydence" ]; then
  echo "FAIL: macOS build did not stage an executable Kaydence.app bundle" >&2
  exit 1
fi
if ! grep -q '<string>io.kaydence.app</string>' "$app_bundle/Contents/Info.plist"; then
  echo "FAIL: staged Kaydence.app is missing its bundle identifier" >&2
  exit 1
fi
if ! grep -q -- '--identifier io.kaydence.app' "$TMP_DIR/codesign-live"; then
  echo "FAIL: staged Kaydence.app was not signed with its bundle identifier" >&2
  exit 1
fi

owned_live_pid() {
  local pid
  pid="$(sed -n 's/.*pid \([0-9][0-9]*\).*/\1/p' "$TMP_DIR/live.log")"
  if [ -z "$pid" ] || [ "$pid" != "$(cat "$TMP_DIR/pid-live.owner")" ]; then
    echo "FAIL: --verify did not report the test fixture's own pid" >&2
    return 1
  fi
  printf '%s' "$pid"
}

live_pid="$(owned_live_pid)"
kill -HUP "$live_pid"
/bin/sleep 0.1
if ! kill -0 "$live_pid" >/dev/null 2>&1; then
  echo "FAIL: verified Kaydence process did not survive launcher hangup" >&2
  exit 1
fi
kill "$live_pid" >/dev/null 2>&1 || true

rm -f "$TMP_DIR/cargo-clean-live"
cached_status="$(run_verify live)"
if [ "$cached_status" -ne 0 ] || [ -e "$TMP_DIR/cargo-clean-live" ]; then
  echo "FAIL: unchanged whisper.cpp build configuration was needlessly invalidated" >&2
  exit 1
fi
cached_pid="$(owned_live_pid)"
kill "$cached_pid" >/dev/null 2>&1 || true

changed_status="$(run_verify live Darwin aarch64-apple-darwin armv8.2-a+fp16)"
if [ "$changed_status" -ne 0 ] || ! grep -q '^GGML_CPU_ARM_ARCH=armv8.2-a+fp16$' "$TMP_DIR/cargo-clean-live"; then
  echo "FAIL: changed whisper.cpp architecture did not invalidate its cached build" >&2
  exit 1
fi
changed_pid="$(owned_live_pid)"
kill "$changed_pid" >/dev/null 2>&1 || true

assert_direct_launch() {
  local pid
  if [ "$(run_verify live "$1" "$2")" -ne 0 ] ||
      ! grep -q -- '--features custom-protocol,asr-whisper ' "$TMP_DIR/cargo-live"; then
    echo "FAIL: $1 --verify rejected a running child or used the wrong ASR adapter" >&2
    cat "$TMP_DIR/live.log" >&2
    exit 1
  fi
  pid="$(owned_live_pid)"
  kill "$pid" >/dev/null 2>&1 || true
}
assert_direct_launch Linux x86_64-unknown-linux-gnu
assert_direct_launch MINGW64_NT x86_64-pc-windows-msvc

if grep -q '^pkill$' "$TMP_DIR"/trace-*; then
  echo "FAIL: launcher attempted to terminate existing app processes" >&2
  exit 1
fi
echo "PASS: portable native defaults, duplicate protection, build-only isolation and launched child verification"
