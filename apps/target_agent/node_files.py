"""Run the target node's pre/post-kubeadm file bundle in a fixed order.

The bundle is OS-level configuration (preinit, prekubeadm, postkubeadm
finalisation), so it stays a set of operator-reviewed scripts. The Agent owns
ordering, idempotency, timeout, capture and evidence; it never invents the
scripts and never executes one outside the bundle root.
"""

from __future__ import annotations

import hashlib
import json
import os
import signal
import subprocess
import time
from pathlib import Path
from typing import Any

PHASES = ("preinit", "prekubeadm", "postkubeadm", "finalize")
DEFAULT_BUNDLE_ROOTS = ("/node_files", "/opt/ai-agent-stack/node-files")
MAX_OUTPUT = 65_536
MAX_TIMEOUT = 3_600
STATE_ENV = "NODE_FILES_STATE_DIR"
ROOTS_ENV = "NODE_FILES_ALLOWED_ROOTS"


class NodeFilesError(Exception):
    def __init__(self, code: str, detail: str = "") -> None:
        super().__init__(code)
        self.code = code
        self.detail = detail


def _roots() -> tuple[Path, ...]:
    value = os.environ.get(ROOTS_ENV)
    if value:
        return tuple(Path(item).resolve() for item in value.split(":") if item)
    return tuple(Path(item).resolve() for item in DEFAULT_BUNDLE_ROOTS)


def _inside(path: Path, root: Path) -> bool:
    try:
        return path == root or root in path.parents
    except OSError:
        return False


def _state_path() -> Path:
    root = Path(os.environ.get(STATE_ENV, "/var/lib/ai-agent-stack/node-files"))
    root.mkdir(parents=True, exist_ok=True)
    return root / "state.json"


def _load_state() -> dict[str, str]:
    try:
        data = json.loads(_state_path().read_text(encoding="utf-8"))
    except (FileNotFoundError, json.JSONDecodeError, OSError):
        return {}
    return data if isinstance(data, dict) else {}


def _save_state(state: dict[str, str]) -> None:
    path = _state_path()
    temporary = path.with_suffix(".tmp")
    temporary.write_text(json.dumps(state, sort_keys=True), encoding="utf-8")
    os.replace(temporary, path)


def _digest(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def _truncate(text: str) -> str:
    return text if len(text) <= MAX_OUTPUT else text[:MAX_OUTPUT] + "\n...[truncated]"


def _validate_bundle(value: Any) -> tuple[Path, Path]:
    if not isinstance(value, str) or not value.strip():
        raise NodeFilesError("NODE_FILES_BUNDLE_REQUIRED")
    bundle = Path(value).resolve()
    if not bundle.is_dir():
        raise NodeFilesError("NODE_FILES_BUNDLE_NOT_FOUND")
    roots = _roots()
    if not roots or not any(_inside(bundle, root) for root in roots):
        raise NodeFilesError("NODE_FILES_BUNDLE_OUTSIDE_ALLOWED_ROOT")
    return bundle, bundle


def _validate_stages(value: Any, bundle: Path) -> list[dict[str, Any]]:
    if not isinstance(value, list) or not value:
        raise NodeFilesError("NODE_FILES_STAGES_REQUIRED")
    if len(value) > 64:
        raise NodeFilesError("NODE_FILES_TOO_MANY_STAGES")
    stages: list[dict[str, Any]] = []
    for entry in value:
        if not isinstance(entry, dict):
            raise NodeFilesError("NODE_FILES_STAGE_INVALID")
        phase = entry.get("phase")
        if phase not in PHASES:
            raise NodeFilesError("NODE_FILES_PHASE_INVALID")
        script = entry.get("script")
        if not isinstance(script, str) or not script.strip():
            raise NodeFilesError("NODE_FILES_SCRIPT_REQUIRED")
        if script.startswith("/") or ".." in Path(script).parts:
            raise NodeFilesError("NODE_FILES_SCRIPT_PATH_INVALID")
        if not script.endswith(".sh"):
            raise NodeFilesError("NODE_FILES_SCRIPT_MUST_BE_SHELL")
        path = (bundle / script).resolve()
        if not _inside(path, bundle) or not path.is_file():
            raise NodeFilesError("NODE_FILES_SCRIPT_NOT_FOUND")
        arguments = entry.get("args", [])
        if not isinstance(arguments, list) or not all(
            isinstance(item, str) and len(item) <= 4096 for item in arguments
        ):
            raise NodeFilesError("NODE_FILES_ARGUMENTS_INVALID")
        timeout = entry.get("timeout_seconds", 600)
        if not isinstance(timeout, int) or not 1 <= timeout <= MAX_TIMEOUT:
            raise NodeFilesError("NODE_FILES_TIMEOUT_INVALID")
        stages.append(
            {
                "phase": phase,
                "script": script,
                "path": path,
                "args": list(arguments),
                "timeout_seconds": timeout,
            }
        )
    return stages


def _run(path: Path, cwd: Path, args: list[str], timeout: int) -> dict[str, Any]:
    started = time.monotonic()
    environment = {
        "PATH": os.environ.get("PATH", "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"),
        "NODE_FILES_ROOT": str(cwd),
        "HOME": os.environ.get("HOME", "/root"),
        "LANG": "C.UTF-8",
    }
    process = subprocess.Popen(
        ["/bin/bash", "-euo", "pipefail", str(path), *args],
        cwd=str(cwd),
        env=environment,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        start_new_session=True,
    )
    try:
        stdout, stderr = process.communicate(timeout=timeout)
    except subprocess.TimeoutExpired:
        os.killpg(process.pid, signal.SIGKILL)
        stdout, stderr = process.communicate()
        return {
            "status": "failed",
            "error_code": "NODE_FILES_TIMEOUT",
            "exit_code": None,
            "stdout": _truncate(stdout or ""),
            "stderr": _truncate(stderr or ""),
            "duration_seconds": round(time.monotonic() - started, 3),
        }
    return {
        "status": "succeeded" if process.returncode == 0 else "failed",
        "error_code": None if process.returncode == 0 else "NODE_FILES_STAGE_FAILED",
        "exit_code": process.returncode,
        "stdout": _truncate(stdout or ""),
        "stderr": _truncate(stderr or ""),
        "duration_seconds": round(time.monotonic() - started, 3),
    }


def execute(payload: dict[str, Any]) -> dict[str, Any]:
    bundle, _ = _validate_bundle(payload.get("bundle_dir"))
    stages = _validate_stages(payload.get("stages"), bundle)
    resume = bool(payload.get("resume", True))
    state = _load_state() if resume else {}
    results: list[dict[str, Any]] = []
    for stage in stages:
        digest = _digest(stage["path"])
        key = f"{stage['phase']}:{stage['script']}:{digest}"
        if resume and state.get(key) == "succeeded":
            results.append(
                {
                    "phase": stage["phase"],
                    "script": stage["script"],
                    "status": "skipped",
                    "reason": "already succeeded",
                    "sha256": digest,
                }
            )
            continue
        outcome = _run(stage["path"], bundle, stage["args"], stage["timeout_seconds"])
        result = {
            "phase": stage["phase"],
            "script": stage["script"],
            "sha256": digest,
            **outcome,
        }
        results.append(result)
        if outcome["status"] != "succeeded":
            _save_state(state)
            return {
                "status": "failed",
                "error_code": outcome["error_code"],
                "failed_stage": stage["script"],
                "stages": results,
                "side_effects": True,
            }
        state[key] = "succeeded"
        _save_state(state)
    return {
        "status": "succeeded",
        "error_code": None,
        "stages": results,
        "side_effects": True,
    }
