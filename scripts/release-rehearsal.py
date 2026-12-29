"""Smoke a native release archive and its shim against loopback assets."""

from __future__ import annotations

import argparse
import ctypes
import hashlib
import json
import os
import re
import select
import shlex
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import time
from collections.abc import Callable, Generator
from contextlib import ExitStack, closing, contextmanager, nullcontext, suppress
from pathlib import Path
from threading import Thread
from typing import IO, Any, TypeVar

SCRIPTS = Path(__file__).resolve().parent
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

sys.path.insert(0, str(SCRIPTS))
import install as release_install

REPO = release_install.REPO
CLIENTS = ("claude", "codex")


MCP_REQUESTS = (
    {
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": {"name": "release-rehearsal", "version": "1"},
        },
    },
    {"method": "notifications/initialized"},
    {"id": 2, "method": "tools/list"},
)


@contextmanager
def keeper_server(
    handler: type[BaseHTTPRequestHandler],
) -> Generator[str, None, None]:
    with ThreadingHTTPServer(("127.0.0.1", 0), handler) as server:
        thread = Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            yield f"http://127.0.0.1:{server.server_port}"
        finally:
            server.shutdown()
            thread.join()


class RehearsalError(RuntimeError):
    pass


class RehearsalInterrupted(BaseException):
    def __init__(self, signum: int) -> None:
        self.signum = signum


class Cancellation:
    def __init__(self) -> None:
        self.signum: int | None = None

    def receive(self, signum: int, _frame: object) -> None:
        # A Python handler can run before a context manager enters __exit__.
        # Record cancellation here and raise only at explicit checkpoints.
        if self.signum is None:
            self.signum = signum

    def check(self) -> None:
        if self.signum is not None:
            raise RehearsalInterrupted(self.signum)


CANCELLATION = Cancellation()
STOP_SIGNALS = (signal.SIGINT, signal.SIGTERM)
CANCEL_INTERVAL = 0.1
T = TypeVar("T")


@contextmanager
def cancel_on_signal() -> Generator[None, None, None]:
    previous = {}
    try:
        for sig in STOP_SIGNALS:
            previous[sig] = signal.signal(sig, CANCELLATION.receive)
        yield
    finally:
        try:
            for sig, handler in previous.items():
                if handler is not None:
                    signal.signal(sig, handler)
            CANCELLATION.check()
        finally:
            CANCELLATION.signum = None


@contextmanager
def cleanup_stack() -> Generator[ExitStack, None, None]:
    cleanup = ExitStack()
    try:
        yield cleanup
    finally:
        previous = signal.pthread_sigmask(signal.SIG_BLOCK, STOP_SIGNALS)
        try:
            cleanup.close()
        finally:
            signal.pthread_sigmask(signal.SIG_SETMASK, previous)


def wait_with_cancellation(operation: Callable[[float], T], timeout: float | None) -> T:
    deadline = time.monotonic() + timeout if timeout is not None else float("inf")
    while True:
        CANCELLATION.check()
        remaining = deadline - time.monotonic()
        try:
            return operation(max(0, min(CANCEL_INTERVAL, remaining)))
        except subprocess.TimeoutExpired as exc:
            if timeout is not None and remaining <= CANCEL_INTERVAL:
                exc.timeout = timeout
                raise


def communicate(
    process: subprocess.Popen[bytes],
    *,
    timeout: float,
) -> tuple[bytes, bytes]:
    return wait_with_cancellation(
        lambda interval: process.communicate(timeout=interval), timeout
    )


def require(condition: bool, message: str) -> None:
    if not condition:
        raise RehearsalError(message)


class ReplyReader:
    def __init__(self, stream: IO[bytes], capture: bytearray | None = None) -> None:
        self.fd = stream.fileno()
        self.pending = bytearray()
        self.capture = capture
        os.set_blocking(self.fd, False)

    def line(self, step: str, *, timeout: float = 10) -> str:
        deadline = time.monotonic() + timeout
        while (end := self.pending.find(b"\n")) < 0:
            CANCELLATION.check()
            left = deadline - time.monotonic()
            if left <= 0:
                raise RehearsalError(f"{step} timed out waiting for a complete reply")
            if not select.select([self.fd], [], [], min(CANCEL_INTERVAL, left))[0]:
                continue
            try:
                chunk = os.read(self.fd, 8192)
            except BlockingIOError:
                continue
            if not chunk:
                raise RehearsalError(f"{step} received no complete reply")
            if self.capture is not None:
                self.capture.extend(chunk)
            self.pending.extend(chunk)
        line = bytes(self.pending[:end])
        del self.pending[: end + 1]
        return line.decode("utf-8")


@contextmanager
def owned_process(
    command: tuple[str | Path, ...],
    cwd: Path,
    env: dict[str, str],
    *,
    stdin: IO[bytes] | int = subprocess.PIPE,
    stdout: int | None = subprocess.PIPE,
    stderr: int | IO[bytes] | None = subprocess.PIPE,
) -> Generator[subprocess.Popen[bytes], None, None]:
    CANCELLATION.check()
    with cleanup_stack() as cleanup:
        # Keep the group ID owned even when communicate() reaps the command.
        leader = cleanup.enter_context(
            subprocess.Popen(
                (sys.executable, "-I", "-c", "import sys; sys.stdin.buffer.read(1)"),
                cwd=cwd,
                env=env,
                stdin=subprocess.PIPE,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
                process_group=0,
            )
        )
        try:
            process = cleanup.enter_context(
                subprocess.Popen(
                    command,
                    cwd=cwd,
                    env=env,
                    stdin=stdin,
                    stdout=stdout,
                    stderr=stderr,
                    process_group=leader.pid,
                )
            )
        finally:
            cleanup.callback(stop_process_group, leader)
        CANCELLATION.check()
        yield process
    CANCELLATION.check()


def stop_process_group(leader: subprocess.Popen[bytes]) -> None:
    with suppress(ProcessLookupError):
        os.killpg(leader.pid, signal.SIGKILL)


def stop_adopted_children() -> None:
    # All owned command contexts have closed. Remaining children are orphans
    # adopted by the rehearsal, including helpers that created a new session.
    while True:
        try:
            exited, _ = os.waitpid(-1, os.WNOHANG)
        except ChildProcessError:
            return
        if exited:
            continue
        pids = set()
        for children in Path("/proc/self/task").glob("*/children"):
            with suppress(FileNotFoundError):
                pids.update(map(int, children.read_text().split()))
        for pid in pids:
            # The PID remains owned until this process reaps the child.
            with suppress(ProcessLookupError):
                os.kill(pid, signal.SIGKILL)
        if pids:
            os.waitpid(-1, 0)


@contextmanager
def reap_detached_children() -> Generator[None, None, None]:
    if sys.platform != "linux":
        yield
        return
    require(
        Path("/proc/thread-self/children").is_file(),
        "Linux descendant cleanup requires the procfs children list",
    )
    get_subreaper, set_subreaper = 37, 36  # linux/prctl.h
    prctl = ctypes.CDLL(None, use_errno=True).prctl
    prctl.argtypes = [ctypes.c_int, *([ctypes.c_ulong] * 4)]

    def set_option(option: int, value: int) -> None:
        if prctl(option, value, 0, 0, 0) == -1:
            error = ctypes.get_errno()
            raise OSError(error, os.strerror(error))

    previous = ctypes.c_int()
    set_option(get_subreaper, ctypes.addressof(previous))
    with cleanup_stack() as cleanup:
        set_option(set_subreaper, 1)
        cleanup.callback(set_option, set_subreaper, previous.value)
        cleanup.callback(stop_adopted_children)
        yield


def loopback_env(base: str, proxy_port: int) -> dict[str, str]:
    proxy = f"http://127.0.0.1:{proxy_port}"
    return {
        "SAI_ENDPOINT": f"{base}/query",
        "SAI_WS_ENDPOINT": f"ws://{base.removeprefix('http://')}/query",
        "SAI_LCD_ENDPOINT": base,
        "HTTP_PROXY": proxy,
        "HTTPS_PROXY": proxy,
        "WS_PROXY": proxy,
        "WSS_PROXY": proxy,
        "ALL_PROXY": proxy,
        "NO_PROXY": "127.0.0.1",
        "UV_OFFLINE": "1",
    }


class Replay:
    def __init__(self, wheel: Path, version: str) -> None:
        self.addr = "0x1111111111111111111111111111111111111111"
        self.assets: dict[str, tuple[bytes, str]] = {}
        self.add_release(wheel, version)
        self.get_requests: list[str] = []
        self.latest = version
        self.submitted: list[str] = []

    def add_release(self, wheel: Path, version: str, *native_assets: Path) -> None:
        sums = []
        path = f"/{REPO}/releases/download/sai-cli/v{version}"
        for asset in (wheel, *native_assets):
            payload = asset.read_bytes()
            sums.append(f"{hashlib.sha256(payload).hexdigest()}  {asset.name}\n")
            self.assets[f"{path}/{asset.name}"] = payload, "application/octet-stream"
        self.assets[f"{path}/SHA256SUMS"] = "".join(sums).encode("ascii"), "text/plain"

    def handler(self) -> type[BaseHTTPRequestHandler]:
        replay = self

        class Handler(BaseHTTPRequestHandler):
            def do_GET(self) -> None:
                if self.path != "/" or self.headers.get("User-Agent", "").startswith(
                    ("sai-cli", "python-httpx/")
                ):
                    replay.get_requests.append(self.path)
                if self.path.startswith(f"/repos/{REPO}/releases?"):
                    asset = json.dumps(
                        [{"tag_name": f"sai-cli/v{replay.latest}"}]
                    ).encode()
                    content_type = "application/json"
                elif self.path in replay.assets:
                    asset, content_type = replay.assets[self.path]
                else:
                    self.send_error(404)
                    return
                self.send_response(200)
                self.send_header("Content-Type", content_type)
                self.send_header("Content-Length", str(len(asset)))
                self.end_headers()
                self.wfile.write(asset)

            def do_POST(self) -> None:
                replay.submitted.append(self.path)
                self.send_error(400)

            def log_message(self, *_args: object) -> None:
                pass

        return Handler


def launcher_interpreter(name: str, launcher: Path) -> Path | None:
    with launcher.open("rb") as file:
        header = file.readline(4096)
    if not header.startswith(b"#!"):
        return None
    interpreter = shlex.split(header[2:].decode())
    if Path(interpreter[0]).name != "env":
        return Path(interpreter[0])
    words = interpreter[1:]
    if words and words[0] == "-S":
        words = words[1:]
    executable = shutil.which(words[0]) if words else None
    require(
        executable is not None, f"{name}'s launcher interpreter was not found on PATH"
    )
    assert executable is not None
    return Path(executable)


class Install:
    def __init__(
        self,
        root: Path,
        diagnostics: Path | None = None,
        *,
        prepared: bool = False,
        clients: tuple[str, ...] = CLIENTS,
        uv: Path | None = None,
    ) -> None:
        self.diagnostics = diagnostics
        self.home = root / "home"
        self.cwd = self.home
        self.sai_home = self.home / ".sai"
        bin_dir = self.home / ".local" / "bin"
        self.sai = bin_dir / "sai"
        self.uv = bin_dir / "uv"
        self.python = self.home / ".local/share/uv/tools/sai-cli/bin/python"
        if prepared:
            self.env = dict(os.environ)
            return
        self.home.mkdir(mode=0o700)
        (self.home / ".codex").mkdir(mode=0o700)
        bin_dir.mkdir(parents=True)
        runtime_dirs = []
        for name in ("uv", *clients):
            tool = str(uv) if name == "uv" and uv is not None else shutil.which(name)
            if tool is None:
                raise RehearsalError(f"{name} is required on PATH")
            launcher = Path(tool).resolve()
            interpreter = launcher_interpreter(name, launcher)
            if interpreter is None:
                (bin_dir / name).symlink_to(launcher)
            else:
                runtime = interpreter.resolve()
                runtime_dirs.append(str(runtime.parent))
                if runtime.name != interpreter.name:
                    runtime_dirs.append(str(interpreter.parent))
                # Run scripts at their real path so their sibling files resolve.
                entry = bin_dir / name
                entry.write_text(f'#!/bin/sh\nexec {shlex.quote(str(launcher))} "$@"\n')
                entry.chmod(0o700)
        self.env = {
            "HOME": str(self.home),
            "SAI_HOME": str(self.sai_home),
            "PATH": os.pathsep.join(
                dict.fromkeys(
                    [str(bin_dir), *runtime_dirs, *os.defpath.split(os.pathsep)]
                )
            ),
            "XDG_CONFIG_HOME": str(self.home / ".config"),
            "XDG_DATA_HOME": str(self.home / ".local/share"),
            "XDG_CACHE_HOME": str(self.home / ".cache"),
            "CODEX_HOME": str(self.home / ".codex"),
            "UV_NO_CONFIG": "1",
            "CI": "1",
        }

    def run(
        self,
        step: str,
        *command: str | Path,
        input_text: str = "",
        check: bool = True,
        timeout: float = 300,
        env: dict[str, str] | None = None,
        cwd: Path | None = None,
    ) -> subprocess.CompletedProcess[str]:
        try:
            # File-backed input stays readable across communicate() timeouts.
            with tempfile.TemporaryFile(dir=self.home) as source:
                source.write(input_text.encode())
                source.seek(0)
                with owned_process(
                    command,
                    cwd or self.cwd,
                    self.env if env is None else env,
                    stdin=source,
                ) as process:
                    out, err = communicate(process, timeout=timeout)
                    result = subprocess.CompletedProcess(
                        command,
                        process.returncode,
                        out.decode(errors="replace"),
                        err.decode(errors="replace"),
                    )
        except subprocess.TimeoutExpired as exc:
            self.log_output(step, exc.output or b"", exc.stderr or b"")
            raise RehearsalError(f"{step} exited 124") from exc
        except OSError as exc:
            raise RehearsalError(f"{step} exited 127") from exc
        self.log_output(step, out, err)
        if check and result.returncode:
            raise RehearsalError(f"{step} exited {result.returncode}")
        return result

    def log_output(self, step: str, stdout: bytes, stderr: bytes) -> None:
        if self.diagnostics is not None:
            with self.diagnostics.open("ab") as log:
                log.write(f"\n[{step}] stdout\n".encode() + stdout)
                log.write(f"\n[{step}] stderr\n".encode() + stderr)

    def json(self, step: str, *args: str, cwd: Path | None = None) -> Any:
        return json.loads(self.run(step, self.sai, "--json", *args, cwd=cwd).stdout)

    def verify_version(self, version: str) -> None:
        result = self.run("Run the launcher", self.sai, "--version")
        require(
            result.stdout.strip().endswith(f" {version}"), f"Expected sai {version}"
        )

    @contextmanager
    def stdio(
        self, step: str, *command: str | Path
    ) -> Generator[tuple[IO[bytes], ReplyReader], None, None]:
        capture = bytearray() if self.diagnostics is not None else None
        with (
            tempfile.TemporaryFile() if capture is not None else nullcontext(None)
        ) as err:
            try:
                with owned_process(
                    command, self.cwd, self.env, stderr=err or subprocess.DEVNULL
                ) as process:
                    assert process.stdout is not None and process.stdin is not None
                    try:
                        yield process.stdin, ReplyReader(process.stdout, capture)
                    except (RehearsalError, BrokenPipeError) as exc:
                        if code := process.poll():
                            raise RehearsalError(f"{step} exited {code}") from exc
                        raise
                    process.stdin.close()
                    try:
                        code = wait_with_cancellation(process.wait, 5)
                    except subprocess.TimeoutExpired as exc:
                        raise RehearsalError(f"{step} exited 124") from exc
                    if code:
                        raise RehearsalError(f"{step} exited {code}")
            finally:
                if err is not None and capture is not None:
                    err.seek(0)
                    self.log_output(step, bytes(capture), err.read())


def rehearse(archive: Path, wheel: Path) -> None:
    match = re.fullmatch(
        r"sai_cli-(\d+\.\d+\.\d+)(?:rc(\d+))?-py3-none-any\.whl", wheel.name
    )
    require(match is not None, "Expected a rehearsal shim wheel")
    assert match is not None
    version = f"{match[1]}-rc.{match[2]}" if match[2] else match[1]
    require(
        archive.name.startswith(f"sai-{version}-"), "Shim and archive versions differ"
    )
    replay = Replay(wheel, version)
    replay.add_release(wheel, version, archive)
    with (
        tempfile.TemporaryDirectory(prefix="sai-rehearsal-") as scratch,
        keeper_server(replay.handler()) as base,
        closing(socket.socket()) as dead_proxy,
    ):
        tool = Install(Path(scratch), clients=())
        dead_proxy.bind(("127.0.0.1", 0))
        tool.env.update(loopback_env(base, dead_proxy.getsockname()[1]))
        tool.env.update(
            UV_PYTHON=sys.executable,
            UV_PYTHON_DOWNLOADS="never",
            SAI_NATIVE_RELEASE_BASE=base,
        )
        tool.run("Install the shim", tool.uv, "tool", "install", wheel)
        tool.verify_version(version)
        initialize = {"jsonrpc": "2.0", **MCP_REQUESTS[0]}
        with tool.stdio("Start native MCP", tool.sai, "mcp", "serve") as (
            send,
            receive,
        ):
            send.write((json.dumps(initialize) + "\n").encode())
            send.flush()
            reply = json.loads(receive.line("MCP initialize"))
        require(
            reply.get("id") == initialize["id"] and "result" in reply,
            "Invalid MCP reply",
        )
        require(
            any(path.endswith(archive.name) for path in replay.get_requests),
            "The shim did not fetch the candidate archive",
        )
        before = list(replay.get_requests)
        tool.verify_version(version)
        require(
            replay.get_requests == before,
            "The verified executable was downloaded again",
        )
        print(f"Verified native Sai {version} and MCP startup through the shim.")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("archive", type=Path, help="native archive matching this host")
    parser.add_argument(
        "wheel", type=Path, help="shim built by native-dist.py rehearsal-wheel"
    )
    args = parser.parse_args()

    def work() -> int:
        with cancel_on_signal(), reap_detached_children():
            rehearse(args.archive.resolve(strict=True), args.wheel.resolve(strict=True))
        return 0

    return report_result(work)


def report_result(work: Callable[[], int]) -> int:
    try:
        return work()
    except (OSError, RehearsalError) as error:
        print(f"error: {error}", file=sys.stderr)
        return 1
    except RehearsalInterrupted as error:
        print(f"interrupted by {signal.Signals(error.signum).name}", file=sys.stderr)
        return 128 + error.signum


if __name__ == "__main__":
    sys.exit(main())
