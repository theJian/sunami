#!/usr/bin/env python3
"""Exercise real daemon recovery with a disposable Electron stand-in."""
import json
import os
from pathlib import Path
import signal
import socket
import subprocess
import sys
import tempfile
import time


def worker():
    mode = Path("mode").read_text()
    with open("starts", "a") as starts:
        print(mode, file=starts)
    if mode == "slow":
        time.sleep(1)
    print(json.dumps(dict(type="engine_ready", pid=os.getpid(), debug_port=1,
                          gpu_osr=False, display_scale=1)), flush=True)
    if mode != "crash":
        for line in sys.stdin:
            if json.loads(line)["type"] == "shutdown":
                return


def check(directory, crash):
    binary = Path(__file__).resolve().parents[3] / "target/debug/sunamid"
    executable = directory / "node_modules/.bin/electron"
    executable.parent.mkdir(parents=True)
    executable.symlink_to(Path(__file__).resolve())
    (directory / "dist").mkdir()
    (directory / "dist/main.js").touch()
    mode = directory / "mode"
    mode.write_text("healthy")
    sock = directory / "daemon.sock"
    proc = subprocess.Popen([binary, "--socket", sock, "--data-dir", directory / "data",
                             "--config-dir", directory / "config"],
                            env=dict(os.environ, SUNAMI_ENGINE_DIR=str(directory)))
    try:
        for _ in range(200):
            if sock.exists():
                break
            time.sleep(.025)
        with socket.socket(socket.AF_UNIX) as client:
            client.settimeout(6)
            client.connect(str(sock))
            reader = client.makefile("rb")

            def call(kind, **fields):
                client.sendall((json.dumps(dict(type=kind, **fields)) + "\n").encode())
                return json.loads(reader.readline())

            pid = call("daemon_status")["engine_pid"]
            if crash:
                mode.write_text("crash")
            else:
                executable.unlink()
            os.kill(pid, signal.SIGTERM)
            for _ in range(140):
                start = time.monotonic()
                state = call("daemon_status")
                assert time.monotonic() - start < .45, "status blocked during backoff"
                if state.get("recovery_paused"):
                    break
                time.sleep(.04)
            assert state.get("recovery_paused"), "retry budget must end in a visible pause"
            assert len((directory / "starts").read_text().splitlines()) == (4 if crash else 1)
            mode.write_text("slow")
            if not crash:
                executable.symlink_to(Path(__file__).resolve())
            assert call("run_command", command="reload-engine", args=[], buffer_id=None)["ok"]
            time.sleep(.3)
            start = time.monotonic()
            call("daemon_status")
            assert time.monotonic() - start < .45, "status blocked during startup"
            for _ in range(100):
                if call("daemon_status")["engine_alive"]:
                    break
                time.sleep(.03)
            assert call("daemon_status")["engine_alive"]
            call("daemon_stop")
            assert proc.wait(timeout=6) == 0
    finally:
        if proc.poll() is None:
            proc.terminate()
            proc.wait(timeout=15)


if __name__ == "__main__":
    if Path(sys.argv[0]).name == "electron":
        worker()
    else:
        for crash in (True, False):
            with tempfile.TemporaryDirectory() as tmp:
                check(Path(tmp), crash)
