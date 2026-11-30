from __future__ import annotations

import os
import selectors
import signal
import subprocess
import time
from typing import Any


def _terminate_process_group(process: subprocess.Popen[bytes]) -> None:
    try:
        os.killpg(process.pid, signal.SIGTERM)
    except ProcessLookupError:
        return
    try:
        process.wait(timeout=2)
        return
    except subprocess.TimeoutExpired:
        pass
    try:
        os.killpg(process.pid, signal.SIGKILL)
    except ProcessLookupError:
        return
    try:
        process.wait(timeout=2)
    except subprocess.TimeoutExpired:
        pass


def run_kubectl(
    arguments: list[str],
    timeout: int = 30,
    max_output_bytes: int = 512 * 1024,
    kubeconfig: str | None = None,
    lease_lost_event: Any = None,
) -> dict[str, Any]:
    allowed_environment = (
        "PATH",
        "HOME",
        "TMPDIR",
        "SSL_CERT_FILE",
        "SSL_CERT_DIR",
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "NO_PROXY",
        "XDG_CACHE_HOME",
    )
    environment = {
        key: os.environ[key]
        for key in allowed_environment
        if key in os.environ
    }
    environment["KUBECONFIG"] = kubeconfig or os.environ.get("KUBECONFIG", "")
    if lease_lost_event is not None and lease_lost_event.is_set():
        return {"available": False, "error": "COMMAND_LEASE_LOST"}
    if max_output_bytes <= 0:
        return {"available": False, "error": "KUBECTL_OUTPUT_LIMIT_EXCEEDED"}
    try:
        process = subprocess.Popen(
            ["kubectl", *arguments],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=False,
            env=environment,
            start_new_session=True,
        )
    except OSError as exc:
        return {"available": False, "error": type(exc).__name__}
    selector = selectors.DefaultSelector()
    buffers: dict[str, bytearray] = {"stdout": bytearray(), "stderr": bytearray()}
    total = 0
    deadline = time.monotonic() + timeout
    try:
        for name, stream in (("stdout", process.stdout), ("stderr", process.stderr)):
            if stream is None:
                continue
            os.set_blocking(stream.fileno(), False)
            selector.register(stream, selectors.EVENT_READ, name)
        while selector.get_map():
            if lease_lost_event is not None and lease_lost_event.is_set():
                _terminate_process_group(process)
                return {"available": False, "error": "COMMAND_LEASE_LOST"}
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                _terminate_process_group(process)
                return {"available": False, "error": "TimeoutExpired"}
            for key, _ in selector.select(timeout=min(0.25, remaining)):
                name = key.data
                chunk = os.read(key.fileobj.fileno(), 8192)
                if not chunk:
                    selector.unregister(key.fileobj)
                    key.fileobj.close()
                    continue
                if total + len(chunk) > max_output_bytes:
                    _terminate_process_group(process)
                    return {
                        "available": False,
                        "error": "KUBECTL_OUTPUT_LIMIT_EXCEEDED",
                        "output_bytes": total + len(chunk),
                    }
                buffers[name].extend(chunk)
                total += len(chunk)
        try:
            returncode = process.wait(timeout=1)
        except subprocess.TimeoutExpired:
            _terminate_process_group(process)
            return {"available": False, "error": "TimeoutExpired"}
    except (OSError, ValueError) as exc:
        _terminate_process_group(process)
        return {"available": False, "error": type(exc).__name__}
    finally:
        selector.close()
        for stream in (process.stdout, process.stderr):
            if stream is not None and not stream.closed:
                stream.close()
    stdout = buffers["stdout"].decode("utf-8", "replace")
    stderr = buffers["stderr"].decode("utf-8", "replace")
    return {
        "available": returncode == 0,
        "returncode": returncode,
        "stdout": stdout,
        "stderr": stderr[-2000:],
    }
