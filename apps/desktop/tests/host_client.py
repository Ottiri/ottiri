"""Shared pieces of the tests that run real Hosts without a window: a protocol client, start and
stop, and snapshots of a profile."""
import hashlib
import json
import os
from pathlib import Path
import shutil
import signal
import stat
import struct
import subprocess as sp
import time
import uuid

from endpoint import WINDOWS, connect, own_environment, reachable
from pair import state_of, stop, wait_for
from workspace import SHELL

WAIT = 15
HOST = "ottirid.exe" if WINDOWS else "ottirid"


def isolated_env(home, runtime):
    env = own_environment(home)
    env.update(
        XDG_RUNTIME_DIR=str(runtime),
        XDG_CONFIG_HOME=str(home / "config"),
        XDG_CACHE_HOME=str(home / "cache"),
        XDG_DATA_HOME=str(home / "data"),
        PI_OFFLINE="1",
        SHELL=SHELL,
        LANG="C.UTF-8",
    )
    return env


def file_sha256(path):
    digest = hashlib.sha256()
    with path.open("rb") as source:
        for chunk in iter(lambda: source.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def tree_snapshot(root):
    """Content/type/mode snapshot; timestamps and socket inode numbers are volatile."""
    result = []
    for path in sorted(root.rglob("*"), key=lambda item: os.fsencode(item.relative_to(root))):
        relative = str(path.relative_to(root))
        metadata = path.lstat()
        mode = stat.S_IMODE(metadata.st_mode)
        if stat.S_ISDIR(metadata.st_mode):
            value = (relative, "dir", mode, None)
        elif stat.S_ISREG(metadata.st_mode):
            value = (relative, "file", mode, file_sha256(path))
        elif stat.S_ISLNK(metadata.st_mode):
            value = (relative, "symlink", mode, os.readlink(path))
        elif stat.S_ISSOCK(metadata.st_mode):
            value = (relative, "socket", mode, None)
        else:
            value = (relative, "special", mode, metadata.st_rdev)
        result.append(value)
    return tuple(result)


def assert_tree_unchanged(root, expected):
    actual = tree_snapshot(root)
    if actual != expected:
        expected_set = set(expected)
        actual_set = set(actual)
        raise AssertionError(
            f"tree changed under {root}: "
            f"removed={sorted(expected_set - actual_set)!r}, "
            f"added={sorted(actual_set - expected_set)!r}"
        )


def copy_profile(source, destination):
    """Copy persistent profile state while omitting live Unix sockets."""
    destination.mkdir(mode=stat.S_IMODE(source.stat().st_mode))
    for path in sorted(source.rglob("*"), key=lambda item: os.fsencode(item.relative_to(source))):
        relative = path.relative_to(source)
        target = destination / relative
        metadata = path.lstat()
        if stat.S_ISDIR(metadata.st_mode):
            target.mkdir(mode=stat.S_IMODE(metadata.st_mode))
        elif stat.S_ISREG(metadata.st_mode):
            shutil.copy2(path, target, follow_symlinks=False)
        elif stat.S_ISLNK(metadata.st_mode):
            target.symlink_to(os.readlink(path))
        elif not stat.S_ISSOCK(metadata.st_mode):
            raise AssertionError(f"refusing to copy special profile entry: {path}")


class ProtocolClient:
    """Minimal protocol-v1 client that keeps a real shell live."""

    def __init__(self, socket_path):
        self.socket = connect(socket_path, WAIT)
        self.send(
            {
                "t": "hello",
                "protocol": {"min": 1, "max": 1},
                "version": "ottiri-host-test",
                "capabilities": [],
            }
        )
        self.hello = self.wait_message("hello")
        self.wait_message("terminals")

    def close(self):
        self.socket.close()

    def send(self, message):
        payload = json.dumps(message, separators=(",", ":")).encode()
        self.socket.sendall(struct.pack(">I", len(payload) + 1) + b"\0" + payload)

    def read_exact(self, length):
        chunks = []
        remaining = length
        while remaining:
            chunk = self.socket.recv(remaining)
            if not chunk:
                raise EOFError("Host closed protocol connection")
            chunks.append(chunk)
            remaining -= len(chunk)
        return b"".join(chunks)

    def receive(self):
        length = struct.unpack(">I", self.read_exact(4))[0]
        frame = self.read_exact(length)
        if frame[0] == 0:
            return json.loads(frame[1:])
        if frame[0] == 1:
            assert len(frame) >= 17
            return ("output", uuid.UUID(bytes=frame[1:17]), frame[17:])
        return ("unknown", frame[0], frame[1:])

    def wait_message(self, kind, request_id=None):
        while True:
            message = self.receive()
            if not isinstance(message, dict) or message.get("t") != kind:
                continue
            if request_id is None or message.get("id") == request_id:
                return message

    def request(self, request_id, message):
        self.send({"id": request_id, **message})
        response = self.wait_message("res", request_id)
        assert "ok" in response, response
        return response["ok"]

    def open_shell(self, terminal, cwd):
        result = self.request(
            1,
            {
                "t": "term.open",
                "spec": {
                    "terminal": str(terminal),
                    "cwd": str(cwd),
                    "shellMode": "raw",
                    "shellCommand": SHELL,
                    "cols": 80,
                    "rows": 24,
                    "meta": {"title": "live-shell"},
                },
            },
        )
        assert result["terminal"] == str(terminal)
        self.request(0, {"t": "term.attach", "terminal": str(terminal)})

    def input(self, request_id, terminal, text):
        self.request(
            request_id,
            {"t": "term.input", "terminal": str(terminal), "data": text},
        )


def endpoint_record(path, process):
    def read_ready():
        if not path.exists():
            return None
        lines = path.read_text().splitlines()
        if len(lines) != 2:
            return None
        link = reachable(lines[1])
        if not link:
            return None
        link.close()
        return int(lines[0]), Path(lines[1])

    return wait_for(read_ready, f"endpoint {path}", process)


def host_hello(endpoint, process):
    pid, socket_path = endpoint_record(endpoint, process)
    client = ProtocolClient(socket_path)
    try:
        assert pid == process.pid
        return client.hello
    finally:
        client.close()


def start_host(folder, profile, env, cwd):
    process = sp.Popen(
        [folder / HOST, "--profile", str(profile), "serve"],
        env=env,
        cwd=cwd,
        start_new_session=True,
    )
    wait_for((profile / "xdg/runtime").exists, "the profile", process)
    endpoint = state_of(profile / "home") / "run/daemon.endpoint"
    hello = host_hello(endpoint, process)
    return process, endpoint, hello


def stop_group(process, force=False):
    if process is None or process.poll() is not None:
        return
    if WINDOWS:
        import win
        # The Host that serves can be a program that this one started.
        for pid in [*win.below(process.pid), process.pid]:
            try:
                program = win.Handle(pid)
                program.send(signal.SIGKILL)
                program.ended(8)
            except OSError:
                pass
        process.wait(timeout=8)
        return
    os.killpg(process.pid, signal.SIGKILL if force else signal.SIGTERM)
    try:
        process.wait(timeout=8)
    except sp.TimeoutExpired:
        os.killpg(process.pid, signal.SIGKILL)
        process.wait(timeout=5)
