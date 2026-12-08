#!/usr/bin/env python3
"""Real snap-host launch smoke through the exact production path.

Instead of replicating launch mechanics (and silently drifting from them),
this script drives the production code itself: it starts a real glass-core
desktop supervisor, talks to the same agent socket Marble uses, and launches
snap desktop entries through desktop_launch_app — the same systemd-scope
wrapping, environment construction, Xauthority handling and WM_CLASS window
attribution production uses, because it IS the production code.

Run on a Linux snap host with snapd, chromium and/or ghostty snaps and an
xmessage-free throwaway environment (the script uses a private XDG_DATA_HOME
and a disposable xfce session, so the host session is untouched).

Usage: python3 smoke-snap-launch.py [--binary PATH] [--timeout 30]

Exit status is zero when every installed snap under test maps a verified
window inside the timeout; failures print the launch error verbatim.
"""
import argparse
import json
import os
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import time
from pathlib import Path


def find_binary(given):
    if given:
        return given
    root = Path(__file__).resolve().parents[3]
    for candidate in (
        root / "target" / "core-release" / "glass-core",
        root / "target" / "release" / "glass-core",
        root / "target" / "debug" / "glass-core",
    ):
        if candidate.is_file():
            return str(candidate)
    found = shutil.which("glass-core")
    if found:
        return found
    raise SystemExit(
        "FAIL: glass-core binary not found; pass --binary or build it first"
    )


class Agent:
    """One JSON-lines request/response per call, exactly like Marble's proxy."""

    def __init__(self, socket_path):
        self.socket_path = str(socket_path)

    def call(self, action, value=None, read_timeout=45):
        request = {"action": action, "value": value if value is not None else {}}
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as stream:
            stream.settimeout(read_timeout)
            stream.connect(self.socket_path)
            stream.sendall(json.dumps(request).encode() + b"\n")
            chunks = []
            while True:
                chunk = stream.recv(1 << 20)
                if not chunk:
                    break
                chunks.append(chunk)
                if b"\n" in chunk:
                    break
        line = b"".join(chunks).split(b"\n", 1)[0]
        response = json.loads(line.decode())
        if response.get("error"):
            raise RuntimeError(response["error"])
        return response


def wait_for_socket(path, deadline_s=90):
    deadline = time.monotonic() + deadline_s
    while time.monotonic() < deadline:
        if path.exists():
            return True
        time.sleep(0.3)
    return False


def wait_for_session(agent, deadline_s=90):
    deadline = time.monotonic() + deadline_s
    last = None
    while time.monotonic() < deadline:
        try:
            status = agent.call("status")
            last = status
            if status.get("sessionId") and status.get("available"):
                return status
        except (RuntimeError, json.JSONDecodeError, OSError) as error:
            last = error
        time.sleep(1.0)
    raise SystemExit(f"FAIL: managed desktop session never became available: {last}")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--binary", default=None)
    parser.add_argument("--timeout", type=float, default=30.0,
                        help="per-launch verification budget in seconds; production "
                             "verifies windows for 10s after the launcher returns, "
                             "and cold snap startups need the headroom")
    args = parser.parse_args()

    binary = find_binary(args.binary)
    for tool in ("snap",):
        if not shutil.which(tool):
            print(f"FAIL: {tool} missing from PATH")
            return 2

    root = Path(tempfile.mkdtemp(prefix="glass-snap-smoke-"))
    data_home = root / "xdg-data"
    config_home = root / "xdg-config" / "glass-core"
    for directory in (data_home, config_home):
        directory.mkdir(parents=True)
    (config_home / "config.toml").write_text('provider = "openai"\nmodel = "test"\n')

    # The exact production wiring: `glass-core connect --local` daemonizes the
    # gateway that serves the desktop agent socket, writes connect.json with
    # the gateway pid, and the managed session starts through the raw start
    # action — the same path a real host deployment and Marble use.
    env = dict(os.environ)
    env["XDG_DATA_HOME"] = str(data_home)
    env["XDG_CONFIG_HOME"] = str(root / "xdg-config")
    env.pop("DISPLAY", None)
    connect = subprocess.run(
        [binary, "connect", "--local"],
        env=env,
        stdin=subprocess.DEVNULL,
        capture_output=True,
    )
    if connect.returncode != 0:
        print(f"FAIL: connect --local exited {connect.returncode}: {connect.stderr.decode()[-800:]}")
        return 1
    gateway_pid = None
    connect_json = data_home / "glass-core" / "connect.json"
    try:
        gateway_pid = json.loads(connect_json.read_text()).get("pid")
    except (OSError, json.JSONDecodeError):
        pass

    failures = []
    tested = 0
    try:
        socket_path = data_home / "glass-core" / "desktop-agent.sock"
        if not wait_for_socket(socket_path):
            print("FAIL: agent socket never appeared")
            return 1
        agent = Agent(socket_path)
        # Start the managed desktop session the way the host deployment does.
        try:
            agent.call("start", read_timeout=15)
        except RuntimeError as error:
            print(f"note: start action returned: {error}")
        status = wait_for_session(agent)
        session_id = status["sessionId"]
        print(f"managed session up: {session_id} ({status.get('environment')})")

        listed = agent.call("launch_app", {"action": "list", "sessionId": session_id})
        entries = {
            entry["desktopEntryId"]: entry
            for entry in listed.get("applications", [])
        }
        snaps = subprocess.run(["snap", "list"], capture_output=True, text=True)
        installed = {line.split()[0] for line in snaps.stdout.splitlines()[1:] if line.split()}

        for snap_name, entry_id in (
            ("chromium", "chromium_chromium"),
            ("ghostty", "ghostty_ghostty"),
        ):
            if snap_name not in installed:
                print(f"SKIP: {snap_name} snap not installed")
                continue
            tested += 1
            if entry_id not in entries:
                print(f"FAIL: {snap_name} — entry {entry_id} not listed by the production discovery")
                failures.append(snap_name)
                continue
            started = time.monotonic()
            try:
                launched = agent.call(
                    "launch_app",
                    {"action": "launch", "sessionId": session_id, "desktopEntryId": entry_id},
                    read_timeout=max(45, args.timeout + 20),
                )
                elapsed = time.monotonic() - started
            except RuntimeError as error:
                elapsed = time.monotonic() - started
                print(f"FAIL: {snap_name} — launch error after {elapsed:.1f}s: {error}")
                failures.append(snap_name)
                continue
            verified = launched.get("verified") is True and launched.get("windowId")
            within = elapsed <= args.timeout + 10  # launcher runtime + 10s verify budget
            label = "PASS" if (verified and within) else "FAIL"
            print(
                f"{label}: {snap_name} — verified={launched.get('verified')} "
                f"windowId={launched.get('windowId')} class={launched.get('wmClass')} "
                f"in {elapsed:.1f}s"
            )
            if not (verified and within):
                failures.append(snap_name)

        # The launch-failure memory is part of the production contract: a
        # failed launch must be visible to later waits through the status.
        bogus = dict(entries.get(entry_id, {}))
        if tested:
            home_applications = None
            # find the session home to plant a broken entry
            for candidate in data_home.rglob("home"):
                if (candidate.parent / "Xauthority").exists() or candidate.is_dir():
                    home_applications = candidate / ".local" / "share" / "applications"
                    break
            if home_applications is not None:
                home_applications.mkdir(parents=True, exist_ok=True)
                broken = home_applications / "smoke-broken_smoke-broken.desktop"
                broken.write_text(
                    "[Desktop Entry]\nType=Application\nName=Smoke Broken\n"
                    "Exec=/nonexistent/smoke-broken-binary\nStartupWMClass=smoke-broken\n"
                )
                try:
                    agent.call(
                        "launch_app",
                        {"action": "launch", "sessionId": session_id,
                         "desktopEntryId": "smoke-broken_smoke-broken"},
                        read_timeout=30,
                    )
                    print("FAIL: broken entry launch unexpectedly succeeded")
                    failures.append("failure-memory")
                except RuntimeError:
                    status_after = agent.call("status")
                    if status_after.get("lastLaunchError"):
                        print("PASS: failure memory — status reports lastLaunchError after the failed launch")
                    else:
                        print("FAIL: failure memory — lastLaunchError missing after a failed launch")
                        failures.append("failure-memory")
    finally:
        if gateway_pid:
            try:
                os.kill(gateway_pid, signal.SIGTERM)
            except OSError:
                pass
        shutil.rmtree(root, ignore_errors=True)

    if tested == 0:
        print("FAIL: no snaps under test are installed")
        return 2
    if failures:
        print(f"FAIL: {', '.join(failures)}")
        return 1
    print(f"PASS: all {tested} snap(s) launched verified windows through the production path")
    return 0


if __name__ == "__main__":
    sys.exit(main())
