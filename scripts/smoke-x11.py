#!/usr/bin/env python3
"""Exercise the real GPUI binary in an isolated native X11 server.

Requires Xvfb, Openbox, xdotool, wmctrl and a Vulkan software/hardware driver.
This is not an XWayland test and does not validate Wayland or macOS.
"""

import argparse
import os
from pathlib import Path
import select
import shutil
import signal
import subprocess
import tempfile
import time

from smoke_profile import POLICY_REVISION, policy_file, seed_policy


def run(*args, env):
    return subprocess.check_output(args, env=env, text=True, timeout=5).strip()


def wait_for(check, description, timeout=30):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        result = check()
        if result:
            return result
        time.sleep(0.1)
    raise RuntimeError(f"Timed out waiting for {description}")


def stop(process):
    if process is not None and process.poll() is None:
        process.terminate()
        try:
            process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait(timeout=5)


def exercise(binary, env, close, logs, screenshot, *, initial_size=None, new_size=(1000, 720)):
    with open(logs / f"app-{close}.log", "w+") as log:
        app = subprocess.Popen([str(binary)], env=env, stdout=log, stderr=log)
        try:
            def find_window():
                if app.poll() is not None:
                    log.seek(0)
                    raise RuntimeError(f"App exited early ({app.returncode}): {log.read()}")
                found = subprocess.run(
                    ["xdotool", "search", "--onlyvisible", "--pid", str(app.pid), "--name", "^kadr$"],
                    env=env, capture_output=True, text=True, timeout=5,
                )
                return found.stdout.splitlines()[0] if found.returncode == 0 else None

            window = wait_for(find_window, "visible kadr window")

            def window_size():
                geometry = run("xdotool", "getwindowgeometry", "--shell", window, env=env)
                fields = dict(line.split("=", 1) for line in geometry.splitlines())
                return int(fields["WIDTH"]), int(fields["HEIGHT"])

            if initial_size is not None:
                wait_for(lambda: window_size() == initial_size, "restored window size", timeout=10)
            run("xdotool", "windowsize", window, *(str(value) for value in new_size), env=env)
            wait_for(lambda: window_size() == new_size, "window resize", timeout=10)
            if screenshot is not None:
                # Explicit opt-in, captures only this test window.
                time.sleep(1)
                run("import", "-window", window, str(screenshot), env=env)
            if close == "wm-delete":
                run("wmctrl", "-i", "-c", hex(int(window)), env=env)
            else:
                run("xdotool", "windowactivate", "--sync", window, env=env)
                run("xdotool", "key", "--clearmodifiers", "ctrl+q", env=env)
            code = app.wait(timeout=15)
            if code != 0:
                log.seek(0)
                raise RuntimeError(f"App failed after {close} ({code}): {log.read()}")
            restored = "restore, " if initial_size is not None else ""
            print(f"PASS: native X11 window map, {restored}resize, {close}, exit 0 (pixels not asserted)")
        finally:
            stop(app)


def exercise_policy(binary, env, logs, language, policy_title):
    env = dict(env, LANGUAGE=language)
    for key in ("XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_CACHE_HOME"):
        env[key] = str(Path(env[key]) / f"first-run-{language}")
    marker = policy_file(env)
    database = Path(env["XDG_DATA_HOME"]) / "kadr" / "kadr.sqlite3"

    def launch(case, exercise):
        logfile = logs / f"policy-{language}-{case}.log"
        with logfile.open("wb") as log:
            app = subprocess.Popen([str(binary), "--smoke-ui"], env=env, stdout=log, stderr=log)
            try:
                exercise(app, logfile)
                assert app.wait(timeout=15) == 0
            except Exception:
                print(logfile.read_text(errors="replace"))
                raise
            finally:
                stop(app)

    def find(app, title):
        if app.poll() is not None:
            raise RuntimeError(f"App exited early ({app.returncode})")
        clients = subprocess.run(
            ["wmctrl", "-lp"], env=env, capture_output=True, text=True, timeout=5,
        )
        # Openbox can respond to wmctrl -m before it publishes its client list.
        if clients.returncode == 1 and clients.stderr.startswith(
            "Cannot get client list properties."
        ):
            return None
        clients.check_returncode()
        for line in clients.stdout.splitlines():
            fields = line.split(maxsplit=4)
            if len(fields) == 5 and fields[2] == str(app.pid) and fields[4] == title:
                return str(int(fields[0], 16))
        return None

    def policy_window(app, logfile):
        window = wait_for(lambda: find(app, policy_title), "usage policy window")
        wait_for(lambda: "kadr-ui-smoke: policy-frame" in logfile.read_text(), "policy frame")
        assert not database.exists()
        assert not find(app, "kadr")
        return window

    def click_action(window, *, agree):
        run("xdotool", "windowactivate", "--sync", window, env=env)
        geometry = dict(line.split("=", 1) for line in
                        run("xdotool", "getwindowgeometry", "--shell", window, env=env).splitlines())
        # Refusal and acceptance sit at opposite ends of the footer.
        x = int(geometry["WIDTH"]) - 60 if agree else 60
        run("xdotool", "mousemove", "--window", window, str(x),
            str(int(geometry["HEIGHT"]) - 40), "click", "1", env=env)

    def press(window, *keys):
        run("xdotool", "windowactivate", "--sync", window, env=env)
        run("xdotool", "key", "--clearmodifiers", "--delay", "120", *keys, env=env)

    def close_without_agreeing(app, logfile):
        window = policy_window(app, logfile)
        run("wmctrl", "-i", "-c", hex(int(window)), env=env)

    def decline(app, logfile):
        click_action(policy_window(app, logfile), agree=False)

    def decline_by_keyboard(app, logfile):
        window = policy_window(app, logfile)
        # The opening Enter must leave the app at the policy. Tab focuses refusal.
        press(window, "Return", "Tab", "Return")

    def main_window(app, logfile):
        window = wait_for(lambda: find(app, "kadr"), "main window after consent")
        wait_for(lambda: not find(app, policy_title), "policy window to close")
        wait_for(lambda: "kadr-ui-smoke: backend-ready" in logfile.read_text(), "media engine")
        assert marker.read_text() == POLICY_REVISION
        run("wmctrl", "-i", "-c", hex(int(window)), env=env)

    def agree_by_keyboard(app, logfile):
        window = policy_window(app, logfile)
        press(window, "End", "Home", "Tab", "shift+Tab", "space")
        main_window(app, logfile)

    def retry(app, logfile):
        window = policy_window(app, logfile)
        click_action(window, agree=True)
        wait_for(lambda: "kadr-ui-smoke: policy-write-error" in logfile.read_text(), "consent error")
        assert find(app, policy_title) == window
        assert not database.exists()
        marker.rmdir()
        click_action(window, agree=True)
        main_window(app, logfile)

    launch("close", close_without_agreeing)
    assert not marker.exists() and not database.exists()
    launch("decline", decline)
    assert not marker.exists() and not database.exists()
    launch("decline-by-keyboard", decline_by_keyboard)
    assert not marker.exists() and not database.exists()
    marker.parent.mkdir(parents=True, exist_ok=True)
    marker.write_text("1\n", encoding="ascii")
    launch("agree-to-new-revision", agree_by_keyboard)
    launch("restart", main_window)
    env["XDG_CONFIG_HOME"] += "-retry"
    env["XDG_DATA_HOME"] += "-retry"
    marker = policy_file(env)
    marker.mkdir(parents=True)
    database = Path(env["XDG_DATA_HOME"]) / "kadr" / "kadr.sqlite3"
    launch("retry", retry)
    print(f"PASS ({language}): policy close, refusal, new revision, restart, and write retry")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--screenshot", type=Path)
    parser.add_argument("--usage-policy", action="store_true")
    args = parser.parse_args()
    binary = args.binary.resolve(strict=True)
    for command in ("Xvfb", "openbox", "xdotool", "wmctrl"):
        if shutil.which(command) is None:
            parser.error(f"Missing executable: {command}")
    screenshot = args.screenshot.resolve() if args.screenshot else None
    env = os.environ.copy()
    for key in (
        "WAYLAND_DISPLAY", "WAYLAND_SOCKET", "WAYLAND_DEBUG", "ZED_HEADLESS",
        "XAUTHORITY", "DBUS_SESSION_BUS_ADDRESS", "DBUS_STARTER_ADDRESS",
        "DBUS_STARTER_BUS_TYPE", "AT_SPI_BUS_ADDRESS", "KADR_PROFILE_DIR",
    ):
        env.pop(key, None)
    with tempfile.TemporaryDirectory(prefix="kadr-x11-") as directory:
        logs = Path(directory)
        runtime = logs / "runtime"
        runtime.mkdir(mode=0o700)
        # Do not write to the user's real settings/history in a smoke check.
        env.update(
            HOME=str(logs), XDG_CONFIG_HOME=str(logs / "config"),
            XDG_DATA_HOME=str(logs / "data"), XDG_CACHE_HOME=str(logs / "cache"),
            XDG_STATE_HOME=str(logs / "state"),
            XDG_RUNTIME_DIR=str(runtime),
        )
        seed_policy(env)
        read_fd, write_fd = os.pipe()
        xvfb = wm = None
        try:
            with open(logs / "xvfb.log", "w") as xlog, open(logs / "wm.log", "w") as wlog:
                xvfb = subprocess.Popen(
                    ["Xvfb", "-displayfd", str(write_fd), "-screen", "0", "1280x900x24", "-nolisten", "tcp"],
                    pass_fds=(write_fd,), stdout=xlog, stderr=xlog,
                )
                os.close(write_fd)
                write_fd = None
                if not select.select([read_fd], [], [], 10)[0]:
                    raise RuntimeError("Xvfb failed to allocate a display")
                display = os.read(read_fd, 64).decode().strip()
                if not display.isdecimal():
                    raise RuntimeError("Invalid Xvfb display number")
                env["DISPLAY"] = f":{display}"
                wm = subprocess.Popen(["openbox"], env=env, stdout=wlog, stderr=wlog)

                def wm_ready():
                    return subprocess.run(
                        ["wmctrl", "-m"], env=env, capture_output=True, timeout=5,
                    ).returncode == 0

                wait_for(wm_ready, "window manager", timeout=10)
                if args.usage_policy:
                    exercise_policy(binary, env, logs, "ru", "Политика использования")
                    exercise_policy(binary, env, logs, "en", "Usage Policy")
                exercise(binary, env, "wm-delete", logs, screenshot)
                exercise(binary, env, "ctrl-q", logs, None, initial_size=(1000, 720), new_size=(960, 680))
        except Exception:
            for name in ("xvfb.log", "wm.log"):
                tail = (logs / name).read_text(errors="replace").splitlines()[-12:]
                print("\n".join(tail))
            raise
        finally:
            stop(wm)
            stop(xvfb)
            os.close(read_fd)
            if write_fd is not None:
                os.close(write_fd)


def interrupt(signum, frame):
    signal.signal(signal.SIGTERM, signal.SIG_IGN)
    raise KeyboardInterrupt


if __name__ == "__main__":
    signal.signal(signal.SIGTERM, interrupt)
    try:
        main()
    except KeyboardInterrupt:
        raise SystemExit(130)
