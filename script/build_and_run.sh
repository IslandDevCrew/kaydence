#!/usr/bin/env bash
set -euo pipefail

usage() {
  echo "usage: $0 [run|--build|--debug|--logs|--telemetry|--verify]"
  echo "Quit Kaydence before launching. To build alongside a running copy, use --build with a fresh CARGO_TARGET_DIR and bundle path."
}

MODE="${1-run}"
if [ "$#" -gt 1 ]; then
  usage >&2
  exit 2
fi
case "$MODE" in
  -h|--help) usage; exit 0 ;;
  run|--build|build|--debug|debug|--logs|logs|--telemetry|telemetry|--verify|verify) ;;
  *) usage >&2; exit 2 ;;
esac

APP_NAME="kaydence"
APP_DISPLAY_NAME="Kaydence"
BUNDLE_ID="io.kaydence.app"
ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
LOG_FILE="${TMPDIR:-/tmp}/kaydence-tauri.log"
CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$ROOT_DIR/target}"
export CARGO_TARGET_DIR
BUILD_PROFILE="${KAYDENCE_BUILD_PROFILE:-release}"
case "$MODE" in
  --debug|debug) BUILD_PROFILE="debug" ;;
esac
case "$BUILD_PROFILE" in
  debug|release) ;;
  *) echo "unsupported build profile: $BUILD_PROFILE" >&2; exit 2 ;;
esac
APP_BINARY="$CARGO_TARGET_DIR/$BUILD_PROFILE/$APP_NAME"
PLATFORM="$(uname -s)"
# Closing the window can leave a live tray process. Refuse to replace or
# launch over it, including when the process check itself is unavailable.
require_idle() {
  local running=0 count
  case "$PLATFORM" in
    MINGW*|MSYS*|CYGWIN*)
      # Git Bash's process list need not include native Windows applications.
      if count="$(powershell.exe -NoProfile -NonInteractive -Command \
          "[System.Diagnostics.Process]::GetProcessesByName('$APP_NAME').Length" | tr -d '\r')" &&
          [[ "$count" =~ ^[0-9]+$ ]]; then
        if [ "$count" = 0 ]; then return 0; fi
        running=1
      fi
      ;;
    *)
      if pgrep -ix "$APP_NAME" >/dev/null; then
        running=1
      elif [ "$?" = 1 ]; then
        return 0
      fi
      ;;
  esac
  if [ "$running" = 1 ]; then
    echo "Kaydence is already running. Quit it from the tray or menu bar before retrying." >&2
  else
    echo "Could not check whether Kaydence is running. Stopping to protect any active session." >&2
  fi
  return 1
}

case "$MODE" in
  --build|build) ;;
  *) require_idle ;;
esac

BACKEND_FEATURES="custom-protocol,asr-whisper"
if [ "$PLATFORM" = "Darwin" ]; then
  BACKEND_FEATURES="custom-protocol,asr-whisper-metal"
fi
cd "$ROOT_DIR"
# Use the native Rust toolchain's architecture even under an emulated shell.
RUST_HOST="$(rustc -vV | sed -n 's/^host: //p' | tr -d '\r')"
if [ -z "$RUST_HOST" ]; then
  echo "could not determine the native Rust host" >&2
  exit 2
fi
# GGML_NATIVE=OFF alone still enables AVX2 on x86 (K-21). Keep explicit
# architecture-specific overrides for reviewed builds (ADR-0014).
export GGML_NATIVE="${GGML_NATIVE:-OFF}"
if [[ "$RUST_HOST" == x86_64-* ]]; then
  portable_env="$(bash scripts/verify-x86-isa-baseline.sh --print-cmake-env)"
  read -r -a defaults <<< "$portable_env"
  for setting in "${defaults[@]}"; do
    key="${setting%%=*}"
    if [ -z "${!key:-}" ]; then export "$key=${setting#*=}"; fi
  done
fi
if [[ "$RUST_HOST" == *-windows-* ]]; then
  APP_BINARY="$APP_BINARY.exe"
fi
if [[ "$RUST_HOST" == *-windows-msvc && "$BUILD_PROFILE" == release ]]; then
  # cmake 0.1.58 otherwise strips the optimizer flags on Visual Studio (#59).
  export CMAKE_C_FLAGS_RELEASE="${CMAKE_C_FLAGS_RELEASE:-/nologo /MD /O2 /Ob2 /DNDEBUG /Brepro /W0}"
  export CMAKE_CXX_FLAGS_RELEASE="${CMAKE_CXX_FLAGS_RELEASE:-/nologo /MD /O2 /Ob2 /DNDEBUG /utf-8 /EHsc /Brepro /W0}"
  export MSYS2_ENV_CONV_EXCL="${MSYS2_ENV_CONV_EXCL:+$MSYS2_ENV_CONV_EXCL;}CMAKE_C_FLAGS_RELEASE;CMAKE_CXX_FLAGS_RELEASE"
fi
WHISPER_BUILD_STAMP="$CARGO_TARGET_DIR/.kaydence-whisper-build-config-$BUILD_PROFILE"
WHISPER_BUILD_CONFIG=""
MACOS_APP_BUNDLE="${KAYDENCE_APP_BUNDLE_DIR:-$CARGO_TARGET_DIR/$BUILD_PROFILE/$APP_DISPLAY_NAME.app}"
if [ "$PLATFORM" = Darwin ]; then
  while [[ "$MACOS_APP_BUNDLE" == */ && "$MACOS_APP_BUNDLE" != / ]]; do
    MACOS_APP_BUNDLE="${MACOS_APP_BUNDLE%/}"
  done
  if [[ "$MACOS_APP_BUNDLE" != /* ]]; then MACOS_APP_BUNDLE="$ROOT_DIR/$MACOS_APP_BUNDLE"; fi
fi
MACOS_BUNDLE_BINARY="$MACOS_APP_BUNDLE/Contents/MacOS/$APP_NAME"
OPEN_BIN="${KAYDENCE_OPEN_BIN:-/usr/bin/open}"
CODESIGN_BIN="${KAYDENCE_CODESIGN_BIN:-/usr/bin/codesign}"
VERIFY_DELAY_SECONDS="${KAYDENCE_VERIFY_DELAY_SECONDS:-2}"

build_frontend() {
  pnpm --filter kaydence-desktop build
}

whisper_build_config() {
  printf 'RUST_HOST=%s\nBACKEND_FEATURES=%s\n' "$RUST_HOST" "$BACKEND_FEATURES"
  env | LC_ALL=C sort | grep -E '^(CC|CXX|GGML_[^=]*|WHISPER_[^=]*|CMAKE_[^=]*)='
}

prepare_whisper_build() {
  local previous_config=""
  WHISPER_BUILD_CONFIG="$(whisper_build_config)"
  if [ -f "$WHISPER_BUILD_STAMP" ]; then
    previous_config="$(cat "$WHISPER_BUILD_STAMP")"
  fi
  if [ "$previous_config" != "$WHISPER_BUILD_CONFIG" ]; then
    if [ "$BUILD_PROFILE" = "release" ]; then
      cargo clean --release --manifest-path apps/desktop/src-tauri/Cargo.toml -p whisper-rs-sys
    else
      cargo clean --manifest-path apps/desktop/src-tauri/Cargo.toml -p whisper-rs-sys
    fi
  fi
}

record_whisper_build_config() {
  mkdir -p "$CARGO_TARGET_DIR"
  printf '%s\n' "$WHISPER_BUILD_CONFIG" >"$WHISPER_BUILD_STAMP"
}

build_backend() {
  # Frontend compilation can also take long enough for a tray app to start.
  if [ -e "$APP_BINARY" ]; then require_idle; fi
  prepare_whisper_build
  if [ "$BUILD_PROFILE" = "release" ]; then
    cargo build --release --features "$BACKEND_FEATURES" --manifest-path apps/desktop/src-tauri/Cargo.toml
  else
    cargo build --features "$BACKEND_FEATURES" --manifest-path apps/desktop/src-tauri/Cargo.toml
  fi
  record_whisper_build_config
}

# Accept new or empty .app directories and only the known layout of a previous
# launcher build. Reject unrelated files, hidden entries and symlinks at any depth.
valid_bundle_output() (
  local path="$1" extra
  [[ "${path##*/}" == ?*.app && ! -L "$path" ]] || exit 1
  [ -e "$path" ] || exit 0
  cd "$path" || exit 1
  extra="$(find . ! \( \
    -type d \( -path . -o -path ./Contents -o -path ./Contents/MacOS \
      -o -path ./Contents/Resources -o -path ./Contents/_CodeSignature \) \
    -o -type f \( -path ./Contents/Info.plist -o -path "./Contents/MacOS/$APP_NAME" \
      -o -path ./Contents/Resources/icon.icns -o -path ./Contents/_CodeSignature/CodeResources \) \
    \) -print)" || exit 1
  [ -z "$extra" ] || exit 1
  [ -d Contents ] || exit 0
  [ -x "Contents/MacOS/$APP_NAME" ] && grep -Fq "<string>$BUNDLE_ID</string>" Contents/Info.plist
)

stage_macos_bundle() (
  local parent="${MACOS_APP_BUNDLE%/*}" scratch
  mkdir -p "${parent:-/}"
  scratch="$(mktemp -d "$parent/.kaydence-stage.XXXXXX")"
  local staged="$scratch/New.app" previous="$scratch/Previous.app"
  # On failure, never clean up a previous bundle that could not be restored.
  trap 'rm -rf "$staged"; rmdir "$scratch" 2>/dev/null || true' EXIT
  local contents_dir="$staged/Contents"
  local resources_dir="$contents_dir/Resources"

  mkdir -p "$contents_dir/MacOS" "$resources_dir"
  cp "$APP_BINARY" "$contents_dir/MacOS/$APP_NAME"
  chmod +x "$contents_dir/MacOS/$APP_NAME"
  cp apps/desktop/src-tauri/icons/icon.icns "$resources_dir/icon.icns"

  cat >"$contents_dir/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDisplayName</key>
  <string>$APP_DISPLAY_NAME</string>
  <key>CFBundleExecutable</key>
  <string>$APP_NAME</string>
  <key>CFBundleIconFile</key>
  <string>icon.icns</string>
  <key>CFBundleIdentifier</key>
  <string>$BUNDLE_ID</string>
  <key>CFBundleName</key>
  <string>$APP_DISPLAY_NAME</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>0.1.0</string>
  <key>CFBundleVersion</key>
  <string>0.1.0</string>
  <key>LSMinimumSystemVersion</key>
  <string>13.0</string>
  <key>NSHighResolutionCapable</key>
  <true/>
  <key>NSMicrophoneUsageDescription</key>
  <string>Kaydence needs microphone access to capture dictation on this Mac.</string>
  <key>NSPrincipalClass</key>
  <string>NSApplication</string>
</dict>
</plist>
PLIST

  "$CODESIGN_BIN" --force --deep --sign - --identifier "$BUNDLE_ID" "$staged" >/dev/null
  valid_bundle_output "$MACOS_APP_BUNDLE" || { echo "Bundle destination changed during build." >&2; exit 1; }
  # Another copy may have started while the new bundle was being built.
  if [ -e "$MACOS_BUNDLE_BINARY" ]; then require_idle; fi
  if [ -d "$MACOS_APP_BUNDLE" ]; then mv "$MACOS_APP_BUNDLE" "$previous"; fi
  if ! mv "$staged" "$MACOS_APP_BUNDLE"; then
    if [ -d "$previous" ]; then mv "$previous" "$MACOS_APP_BUNDLE"; fi
    exit 1
  fi
  if [ -d "$previous" ]; then
    valid_bundle_output "$previous" || { echo "Preserved unexpected files in $previous" >&2; exit 1; }
    rm -rf "$previous"
  fi
)

build_app() {
  if [ "$PLATFORM" = Darwin ] && ! valid_bundle_output "$MACOS_APP_BUNDLE"; then
    echo "Choose a new .app path or a previously staged Kaydence bundle." >&2
    return 2
  fi
  case "$MODE" in
    --build|build)
      if [ -e "$APP_BINARY" ] || { [ "$PLATFORM" = Darwin ] && [ -e "$MACOS_BUNDLE_BINARY" ]; }; then
        require_idle
      fi
      ;;
  esac
  build_frontend
  build_backend
  if [ "$PLATFORM" = "Darwin" ]; then
    stage_macos_bundle
  fi
}

launch_app() {
  if [ "$PLATFORM" = "Darwin" ]; then
    "$OPEN_BIN" -n --stdout "$LOG_FILE" --stderr "$LOG_FILE" "$MACOS_APP_BUNDLE"
    APP_PID=""
    return
  fi

  nohup "$APP_BINARY" </dev/null >"$LOG_FILE" 2>&1 &
  APP_PID=$!
}

verify_app() {
  local pid
  launch_app
  sleep "$VERIFY_DELAY_SECONDS"

  if [ "$PLATFORM" = "Darwin" ]; then
    # LaunchServices doesn't return the app PID. We required an empty
    # process list just before handing off the bundle.
    for pid in $(pgrep -ix "$APP_NAME" 2>/dev/null || true); do
      if kill -0 "$pid" >/dev/null 2>&1; then
        echo "Kaydence is running (pid $pid)"
        return 0
      fi
    done

    echo "Kaydence did not remain running after LaunchServices opened $MACOS_APP_BUNDLE." >&2
    tail -n 40 "$LOG_FILE" >&2 || true
    return 1
  fi

  if kill -0 "$APP_PID" >/dev/null 2>&1; then
    echo "Kaydence is running (pid $APP_PID)"
    return 0
  fi

  local exit_status
  if wait "$APP_PID"; then
    exit_status=0
  else
    exit_status=$?
  fi

  echo "Kaydence exited before verification (status $exit_status)." >&2
  tail -n 40 "$LOG_FILE" >&2 || true
  return 1
}

build_app
case "$MODE" in
  --build|build) exit 0 ;;
esac
# The build can take minutes. Check again before opening the app or debugger.
require_idle
case "$MODE" in
  run)
    if [ "$PLATFORM" = "Darwin" ]; then
      exec "$OPEN_BIN" -W -n --stdout "$LOG_FILE" --stderr "$LOG_FILE" "$MACOS_APP_BUNDLE"
    fi
    exec "$APP_BINARY"
    ;;
  --debug|debug)
    if [ "$PLATFORM" = "Darwin" ]; then
      lldb -- "$MACOS_BUNDLE_BINARY"
    else
      lldb -- "$APP_BINARY"
    fi
    ;;
  --logs|logs)
    if [ "$PLATFORM" = "Darwin" ]; then
      launch_app
      tail -f "$LOG_FILE"
    else
      "$APP_BINARY" 2>&1 | tee "$LOG_FILE"
    fi
    ;;
  --telemetry|telemetry)
    launch_app
    /usr/bin/log stream --info --style compact --predicate 'process CONTAINS "kaydence"'
    ;;
  --verify|verify)
    verify_app
    ;;
esac
