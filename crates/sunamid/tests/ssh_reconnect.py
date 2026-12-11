#!/usr/bin/env python3
"""Live reconnect regression. Run after building sunamid and the Electron worker."""
import json
import os
from pathlib import Path
import signal
import socket
import socketserver
import struct
import subprocess
import sys
import tempfile
import time


class SocksFixture(socketserver.StreamRequestHandler):
    def handle(self):
        greeting = self.rfile.read(2)
        if len(greeting) != 2:
            return
        self.rfile.read(greeting[1])
        self.wfile.write(b"\x05\x00")
        _, _, _, kind = self.rfile.read(4)
        if kind == 1:
            host = socket.inet_ntoa(self.rfile.read(4))
        elif kind == 3:
            host = self.rfile.read(self.rfile.read(1)[0]).decode()
        else:
            return
        port = struct.unpack("!H", self.rfile.read(2))[0]
        if (host, port) != ("127.0.0.1", 18765):
            return
        self.wfile.write(b"\x05\x00\x00\x01" + b"\x00" * 6)
        request = self.rfile.readline()
        if request.startswith(b"GET /fixture "):
            Path(os.environ["SSH_FIXTURE"], "served").write_text(str(os.getpid()))
        self.wfile.write(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")


def serve_ssh():
    directory = Path(os.environ["SSH_FIXTURE"])
    if (directory / "fail").exists():
        sys.exit(1)
    port = int(sys.argv[sys.argv.index("-D") + 1].split(":")[1])
    with socketserver.ThreadingTCPServer(("127.0.0.1", port), SocksFixture) as server:
        server.daemon_threads = True
        (directory / "pid").write_text(str(os.getpid()))
        server.serve_forever()


def wait_until(predicate):
    deadline = time.monotonic() + 8
    while time.monotonic() < deadline:
        if predicate():
            return
        time.sleep(.025)
    raise AssertionError("fixture condition timed out")


def test_reconnect(directory):
    root = Path(__file__).resolve().parents[3]
    (directory / "ssh").symlink_to(Path(__file__).resolve())
    sock = directory / "daemon.sock"
    env = dict(os.environ, SSH_FIXTURE=str(directory), SUNAMI_ENGINE_DIR=str(root / "engine"),
               PATH=str(directory) + os.pathsep + os.environ["PATH"])
    proc = subprocess.Popen([root / "target/debug/sunamid", "--socket", sock, "--data-dir",
                             directory / "data", "--config-dir", directory / "config"], env=env)
    try:
        wait_until(sock.exists)
        with socket.socket(socket.AF_UNIX) as client:
            client.settimeout(8)
            client.connect(str(sock))
            stream = client.makefile("rb")

            def send(kind, **fields):
                client.sendall((json.dumps(dict(type=kind, **fields)) + "\n").encode())

            def wait_status(disconnected, message):
                while True:
                    event = json.loads(stream.readline())
                    status = event.get("status_bar", {})
                    if (status.get("ssh_disconnected") == disconnected and
                            message in (status.get("echo_message") or "")):
                        return

            send("attach_window", cols=80, rows=25, cell_w=10, cell_h=20, dpr=1,
                 initial_urls=["http://127.0.0.1:18765/fixture"],
                 context=dict(kind="ssh", host="fixture", session_id="test"), ssh_host="fixture")
            served = directory / "served"
            wait_until(served.exists)
            old_pid = int(served.read_text())
            os.kill(old_pid, signal.SIGTERM)
            wait_status(True, "disconnected")
            (directory / "fail").touch()
            send("run_command", command="reconnect-ssh", args=[], buffer_id=None)
            wait_status(True, "failed")
            (directory / "fail").unlink()
            send("run_command", command="reconnect-ssh", args=[], buffer_id=None)
            wait_status(False, "reconnected")
            send("run_command", command="reload-no-cache", args=[], buffer_id=None)
            wait_until(lambda: served.read_text() != str(old_pid))
            assert served.read_text() == (directory / "pid").read_text()
            # A fresh worker has no proxy configuration of its own.
            served.unlink()
            send("daemon_status")
            while True:
                event = json.loads(stream.readline())
                if event["type"] == "daemon_status_result":
                    break
            os.kill(event["engine_pid"], signal.SIGTERM)
            wait_until(served.exists)
            assert served.read_text() == (directory / "pid").read_text()
            send("daemon_stop")
            assert proc.wait(timeout=6) == 0
    finally:
        if proc.poll() is None:
            proc.terminate()
            proc.wait(timeout=15)


if __name__ == "__main__":
    if Path(sys.argv[0]).name == "ssh":
        serve_ssh()
    else:
        with tempfile.TemporaryDirectory() as tmp:
            test_reconnect(Path(tmp))
