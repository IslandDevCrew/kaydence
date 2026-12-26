#!/usr/bin/env bash
# GitHub-hosted Ubuntu only. The caller supplies Xvfb and a disposable session bus.
# xvfb-run -a dbus-run-session -- bash tests/linux-desktop-smoke.sh target/release/bundle/deb
set -euo pipefail

if [[ $# != 1 || ${GITHUB_ACTIONS:-} != true || ${CI:-} != true ||
      ${RUNNER_ENVIRONMENT:-} != github-hosted || ${RUNNER_OS:-} != Linux ||
      $EUID == 0 || ! -d ${RUNNER_TEMP:-} ]] || ! grep -qx 'ID=ubuntu' /etc/os-release; then
  echo "Requires a non-root GitHub-hosted Ubuntu runner and one deb directory." >&2
  exit 2
fi
if [[ ! ${DISPLAY:-} =~ ^:[0-9]+$ || ${XAUTHORITY:-} != */xvfb-run.*/Xauthority ||
      ! -O ${XAUTHORITY:-} || ${DBUS_SESSION_BUS_ADDRESS:-} != unix:* ||
      $(readlink "/proc/$PPID/exe") != /usr/bin/dbus-run-session ]]; then
  echo "Refusing to use an existing desktop. Run under xvfb-run -a dbus-run-session --." >&2
  exit 2
fi

# Popen retains ownership of the exact child until it is reaped. Never look up
# or signal a process by name, a saved PID, or an inherited control socket.
exec /usr/bin/python3 -I - "$1" <<'PY'
import os, shlex, signal, stat, subprocess as sp, sys, tempfile, time
from pathlib import Path

def require(ok, message):
    if not ok:
        raise SystemExit(f"FAIL: {message}")

def interrupted(signum, frame):
    raise SystemExit(128 + signum)

signal.signal(signal.SIGTERM, interrupted)
signal.signal(signal.SIGHUP, interrupted)
debs = list(Path(sys.argv[1]).resolve().glob("*.deb"))
require(len(debs) == 1 and debs[0].is_file() and not debs[0].is_symlink(),
        "expected exactly one regular .deb")

with tempfile.TemporaryDirectory(prefix="kyd-", dir=os.environ["RUNNER_TEMP"]) as tmp:
    work = Path(tmp).resolve()
    env = {key: os.environ[key] for key in ("DISPLAY", "XAUTHORITY", "DBUS_SESSION_BUS_ADDRESS")}
    env.update(PATH="/usr/bin:/bin", LANG="C.UTF-8", TMPDIR=str(work), GDK_BACKEND="x11",
               GSETTINGS_BACKEND="memory", LIBGL_ALWAYS_SOFTWARE="1", WEBKIT_DISABLE_DMABUF_RENDERER="1",
               ALSA_CONFIG_PATH="/dev/null", PULSE_SERVER=f"unix:{work}/no-pulse")
    for key in ("HOME", "XDG_DATA_HOME", "XDG_CONFIG_HOME", "XDG_STATE_HOME", "XDG_CACHE_HOME", "XDG_RUNTIME_DIR"):
        (work / key).mkdir(mode=0o700)
        env[key] = str(work / key)
    # Use the GTK development stack already required by Tauri. This is a
    # separate test process and is never installed or linked into Kaydence.
    probe = work / "accessible-views"
    source = Path("tests/linux-accessibility.c").resolve(strict=True)
    flags = sp.check_output(["pkg-config", "--cflags", "--libs", "atspi-2", "gobject-2.0"],
                            env=env, cwd=work, timeout=10, text=True)
    sp.run(["cc", "-std=c11", "-Wall", "-Wextra", "-Werror", str(source), "-o", probe,
            *shlex.split(flags)], cwd=work, env=env, timeout=30, check=True)
    sp.run(["gdbus", "call", "--session", "--dest", "org.a11y.Bus",
            "--object-path", "/org/a11y/bus", "--method", "org.freedesktop.DBus.Properties.Set",
            "org.a11y.Status", "IsEnabled", "<true>"],
           env=env, cwd=work, timeout=10, check=True)
    pkg = work / "pkg"
    sp.run(["/usr/bin/dpkg-deb", "-x", debs[0], pkg], env=env, cwd=work, timeout=30, check=True)
    app, ctl = (pkg / "usr/bin" / name for name in ("kaydence", "kaydence-ctl"))
    for exe in (app, ctl):
        require(exe.resolve() == exe and exe.is_file() and os.access(exe, os.X_OK),
                f"missing or unsafe packaged {exe.name}")

    profile = Path(env["XDG_DATA_HOME"]) / "io.kaydence.app"
    control = Path(env["XDG_RUNTIME_DIR"]) / "kaydence/control.sock"
    def status(exe):
        result = sp.run([exe, "record", "status"], cwd=work, env=env, stdin=sp.DEVNULL,
                        capture_output=True, timeout=5)
        return result.returncode, result.stdout

    def check_mode(path, mode):
        info = path.lstat()
        require(info.st_uid == os.getuid() and info.st_mode == mode, f"unsafe owner or mode on {path.name}")

    # Plain bytes, never audio. First prove these filenames trigger both startup
    # cleanup paths, then recreate them to detect a duplicate touching either one.
    token = "01ARZ3NDEKTSV4RRFFQ69G5FAV"
    probes = (profile / f"practice/sessions/{token}.wav", profile / f"sessions/{token}.erase")
    for path in probes:
        path.parent.mkdir(parents=True, mode=0o700)
        path.write_bytes(b"synthetic")
    require(status(ctl) == (2, b""), "expected an empty control runtime")
    owner = sp.Popen([app], cwd=work, env=env, stdin=sp.DEVNULL, stdout=sp.DEVNULL, umask=0o022)
    try:
        deadline = time.monotonic() + 30
        while not control.is_socket() or status(ctl) == (2, b""):
            require(owner.poll() is None, "desktop exited before control socket startup")
            require(time.monotonic() < deadline, "control socket startup timed out")
            time.sleep(0.1)
        for exe in (ctl, app):
            require(status(exe) == (0, b"idle\n"), f"{exe.name} did not report idle")
        for directory in (profile, control.parent):
            check_mode(directory, stat.S_IFDIR | 0o700)
        for file in (profile / ".desktop-owner.sqlite3", profile / "history.sqlite3"):
            check_mode(file, stat.S_IFREG | 0o600)
        check_mode(control, stat.S_IFSOCK | 0o600)
        original = control.lstat().st_ino
        for path in probes:
            require(not path.exists(), "startup cleanup did not consume its synthetic fixture")
            path.write_bytes(b"synthetic")

        sp.run([probe, str(owner.pid)], cwd=work, env=dict(env, KAY_TEST_PRIVATE_BUS="1"),
               stdin=sp.DEVNULL, timeout=60, check=True)
        require(owner.poll() is None, "desktop exited while navigating views")

        # Same profile, distinct runtime. A socket collision cannot pass this test.
        other = work / "other-runtime"
        other.mkdir(mode=0o700)
        with (work / "duplicate.log").open("w+b") as log:
            duplicate = sp.run([app], cwd=work, env=dict(env, XDG_RUNTIME_DIR=str(other)),
                               stdin=sp.DEVNULL, stdout=sp.DEVNULL, stderr=log, timeout=15)
            log.seek(0)
            message = log.read()
            require(duplicate.returncode == 1 and b"could not own this profile" in message
                    and b"database is locked" in message, "duplicate did not hit the SQLite profile lock")
        require(all(p.read_bytes() == b"synthetic" for p in probes), "duplicate ran startup cleanup")
        require(owner.poll() is None and control.lstat().st_ino == original, "original owner changed")
        for exe in (ctl, app):
            require(status(exe) == (0, b"idle\n"), f"original desktop lost {exe.name} control")
    finally:
        if owner.poll() is None:
            owner.terminate()
            try:
                owner.wait(timeout=4)
            except sp.TimeoutExpired:
                owner.kill()
                owner.wait(timeout=3)
print("PASS: packaged Linux idle control, private modes and duplicate profile refusal in Xvfb")
PY
