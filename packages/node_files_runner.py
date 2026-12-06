"""Run an EPH or target node file bundle in a fixed order.

The bundle is OS-level configuration (preinit, prekubeadm, postkubeadm
finalisation), so it stays a set of operator-reviewed scripts. The Agent owns
ordering, idempotency, timeout, capture and evidence; it never invents the
scripts and never executes one outside the bundle root.
"""

from __future__ import annotations

import hashlib
import json
import os
import re
import shutil
import signal
import subprocess
import tarfile
import tempfile
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path
from typing import Any

from packages.agent_memory import (
    failure_signature,
    learn_fix,
    rank_repairs,
    remember_experience,
    suggest_fixes,
)

PHASES = ("preinit", "prekubeadm", "postkubeadm", "finalize")
MANIFEST_NAMES = ("manifest.yaml", "manifest.yml")
DIGEST_RE = re.compile(r"^[0-9a-f]{64}$")
MAX_MANIFEST_BYTES = 262_144
ENV_KEY = re.compile(r"^[A-Z][A-Z0-9_]{0,63}$")
DEFAULT_BUNDLE_ROOTS = ("/node_files", "/opt/ai-agent-stack/node-files")
MAX_OUTPUT = 65_536
MAX_ARCHIVE_BYTES = 32 * 1024 * 1024
MAX_ARCHIVE_FILES = 256
MAX_EXTRACTED_BYTES = 64 * 1024 * 1024
MAX_TIMEOUT = 3_600
MAX_REPAIRS = 4
MAX_PREFLIGHT_ITEMS = 32
COMMAND_NAME = re.compile(r"^[A-Za-z0-9._+-]{1,64}$")
STATE_ENV = "NODE_FILES_STATE_DIR"
ROOTS_ENV = "NODE_FILES_ALLOWED_ROOTS"
IMAGE_ROOT_ENV = "NODE_FILES_BUNDLE_ROOT"


class NodeFilesError(Exception):
    def __init__(self, code: str, detail: str = "") -> None:
        super().__init__(code)
        self.code = code
        self.detail = detail


def _roots() -> tuple[Path, ...]:
    value = os.environ.get(ROOTS_ENV)
    configured = (
        tuple(Path(item).resolve() for item in value.split(":") if item)
        if value
        else tuple(Path(item).resolve() for item in DEFAULT_BUNDLE_ROOTS)
    )
    # A downloaded bundle lives in the Agent's own cache, which is not one of
    # the operator-provided roots. It is still a fixed, managed directory.
    return (*configured, (_state_path().parent / "bundles").resolve())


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


class _NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


def _allowed_origins() -> tuple[str, ...]:
    value = os.environ.get("NODE_FILES_BUNDLE_ORIGINS", "")
    if value.strip():
        return tuple(item.strip().rstrip("/") for item in value.split(",") if item.strip())
    # Local development and loopback platform URLs are the safe default; a
    # production Agent sets the exact platform origin.
    return ("https://", "http://127.0.0.1", "http://localhost")


def _download(url: str) -> bytes:
    parsed = urllib.parse.urlparse(url)
    if parsed.scheme not in ("http", "https") or not parsed.netloc:
        raise NodeFilesError("NODE_FILES_BUNDLE_URL_INVALID")
    origin = f"{parsed.scheme}://{parsed.netloc}"
    allowed = _allowed_origins()
    if not any(origin == item or origin.startswith(item) for item in allowed):
        raise NodeFilesError("NODE_FILES_BUNDLE_URL_NOT_ALLOWED")
    request = urllib.request.Request(url, headers={"User-Agent": "ai-agent-stack-node-files/1.0"})
    opener = urllib.request.build_opener(_NoRedirect)
    try:
        with opener.open(request, timeout=60) as response:
            if response.status != 200:
                raise NodeFilesError("NODE_FILES_BUNDLE_DOWNLOAD_FAILED")
            chunks: list[bytes] = []
            total = 0
            while True:
                chunk = response.read(1 << 20)
                if not chunk:
                    break
                total += len(chunk)
                if total > MAX_ARCHIVE_BYTES:
                    raise NodeFilesError("NODE_FILES_BUNDLE_ARCHIVE_TOO_LARGE")
                chunks.append(chunk)
            return b"".join(chunks)
    except urllib.error.HTTPError as exc:
        raise NodeFilesError("NODE_FILES_BUNDLE_DOWNLOAD_FAILED", str(exc.code)) from exc
    except (urllib.error.URLError, OSError, ValueError) as exc:
        raise NodeFilesError("NODE_FILES_BUNDLE_DOWNLOAD_FAILED", str(exc)) from exc


def _safe_member(name: str) -> bool:
    if not name or name.startswith("/") or "\\" in name or "\x00" in name:
        return False
    parts = Path(name).parts
    return bool(parts) and ".." not in parts


def _extract_archive(data: bytes, staging: Path) -> None:
    staging.mkdir(parents=True, exist_ok=True)
    try:
        archive = tarfile.open(fileobj=__import__("io").BytesIO(data), mode="r:gz")
    except (tarfile.TarError, OSError) as exc:
        raise NodeFilesError("NODE_FILES_BUNDLE_ARCHIVE_INVALID", str(exc)) from exc
    count = 0
    extracted = 0
    try:
        for member in archive:
            if member.isdir():
                if not _safe_member(member.name):
                    raise NodeFilesError("NODE_FILES_BUNDLE_ARCHIVE_INVALID")
                (staging / member.name).mkdir(parents=True, exist_ok=True)
                continue
            if not member.isfile() or not _safe_member(member.name):
                raise NodeFilesError("NODE_FILES_BUNDLE_ARCHIVE_INVALID")
            count += 1
            if count > MAX_ARCHIVE_FILES:
                raise NodeFilesError("NODE_FILES_BUNDLE_ARCHIVE_TOO_MANY_FILES")
            extracted += member.size
            if extracted > MAX_EXTRACTED_BYTES:
                raise NodeFilesError("NODE_FILES_BUNDLE_ARCHIVE_TOO_LARGE")
            source = archive.extractfile(member)
            if source is None:
                raise NodeFilesError("NODE_FILES_BUNDLE_ARCHIVE_INVALID")
            target = staging / member.name
            target.parent.mkdir(parents=True, exist_ok=True)
            with source, target.open("wb") as handle:
                shutil.copyfileobj(source, handle, length=1 << 20)
            target.chmod(0o755 if member.mode & 0o111 else 0o644)
    finally:
        archive.close()


def _materialize_bundle(payload: dict[str, Any]) -> Path:
    url = payload.get("bundle_url")
    expected = payload.get("bundle_sha256")
    if not isinstance(url, str) or not url:
        raise NodeFilesError("NODE_FILES_BUNDLE_URL_REQUIRED")
    if not isinstance(expected, str) or not DIGEST_RE.fullmatch(expected):
        raise NodeFilesError("NODE_FILES_BUNDLE_DIGEST_REQUIRED")
    cache = _state_path().parent / "bundles" / expected
    if cache.is_dir() and any((cache / name).is_file() for name in MANIFEST_NAMES):
        return cache
    data = _download(url)
    actual = hashlib.sha256(data).hexdigest()
    if actual != expected:
        raise NodeFilesError(
            "NODE_FILES_BUNDLE_DIGEST_MISMATCH",
            f"expected {expected}, got {actual}",
        )
    root = _state_path().parent / "bundles"
    root.mkdir(parents=True, exist_ok=True)
    staging = root / f".{expected}.{os.getpid()}.{time.monotonic_ns()}"
    try:
        _extract_archive(data, staging)
        if not any((staging / name).is_file() for name in MANIFEST_NAMES):
            raise NodeFilesError("NODE_FILES_MANIFEST_REQUIRED")
        try:
            os.replace(staging, cache)
        except OSError:
            # Another process materialised the same digest first.
            if not cache.is_dir():
                raise
    finally:
        if staging.exists():
            shutil.rmtree(staging, ignore_errors=True)
    return cache


def resolve_image_bundle(
    payload: dict[str, Any], bundle_root: str | None = None
) -> Path | None:
    """Return the reviewed bundle already installed by the node image.

    When an image root is configured the host is appliance-like: the bundle
    must exist locally and a missing digest is a hard failure. No runtime
    download is attempted, so the installed image stays the single source of
    truth for OS-level scripts.
    """
    root_value = bundle_root if bundle_root is not None else os.environ.get(IMAGE_ROOT_ENV, "")
    if not root_value:
        return None
    root = Path(root_value).resolve()
    digest = payload.get("bundle_sha256")
    if not isinstance(digest, str) or not DIGEST_RE.fullmatch(digest):
        raise NodeFilesError("NODE_FILES_BUNDLE_DIGEST_REQUIRED")
    bundle = (root / digest).resolve()
    if not _inside(bundle, root) or bundle == root:
        raise NodeFilesError("NODE_FILES_BUNDLE_OUTSIDE_IMAGE_ROOT")
    if not bundle.is_dir():
        raise NodeFilesError(
            "NODE_FILES_BUNDLE_NOT_PROVISIONED",
            f"{digest} is not installed under {root}; rebuild or update the node image",
        )
    if not any((bundle / name).is_file() for name in MANIFEST_NAMES):
        raise NodeFilesError("NODE_FILES_MANIFEST_REQUIRED")
    return bundle


def _resolve_bundle(payload: dict[str, Any]) -> Path:
    value = payload.get("bundle_dir")
    if isinstance(value, str) and value.strip():
        bundle, _ = _validate_bundle(value)
        return bundle
    installed = resolve_image_bundle(payload)
    if installed is not None:
        return _validate_bundle(str(installed))[0]
    return _validate_bundle(str(_materialize_bundle(payload)))[0]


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


def _load_manifest_document(bundle: Path, value: Any) -> dict[str, Any]:
    name = value if isinstance(value, str) and value.strip() else None
    candidates = [bundle / name] if name else [bundle / item for item in MANIFEST_NAMES]
    for path in candidates:
        resolved = path.resolve()
        if not _inside(resolved, bundle) or not resolved.is_file():
            continue
        if resolved.suffix not in (".yaml", ".yml"):
            raise NodeFilesError("NODE_FILES_MANIFEST_INVALID")
        if resolved.stat().st_size > MAX_MANIFEST_BYTES:
            raise NodeFilesError("NODE_FILES_MANIFEST_TOO_LARGE")
        try:
            import yaml
        except ImportError as exc:  # pragma: no cover - dependency is declared
            raise NodeFilesError("NODE_FILES_MANIFEST_UNAVAILABLE") from exc
        try:
            document = yaml.safe_load(resolved.read_text(encoding="utf-8"))
        except (yaml.YAMLError, OSError) as exc:
            raise NodeFilesError("NODE_FILES_MANIFEST_INVALID", str(exc)) from exc
        if not isinstance(document, dict):
            raise NodeFilesError("NODE_FILES_MANIFEST_INVALID")
        return document
    if name:
        raise NodeFilesError("NODE_FILES_MANIFEST_NOT_FOUND")
    raise NodeFilesError("NODE_FILES_STAGES_REQUIRED")


def _manifest_value(payload: dict[str, Any]) -> Any:
    """The platform command payload cannot use the forbidden key `manifest`."""
    value = payload.get("manifest_name")
    return value if isinstance(value, str) and value else payload.get("manifest")


def _load_manifest(bundle: Path, value: Any) -> Any:
    return _load_manifest_document(bundle, value).get("stages")


def _validate_checksums(bundle: Path, document: dict[str, Any]) -> dict[str, str]:
    """Optional manifest-wide script digests, verified before any stage runs."""
    value = document.get("checksums")
    if value is None:
        return {}
    if not isinstance(value, dict) or len(value) > 500:
        raise NodeFilesError("NODE_FILES_CHECKSUM_INVALID")
    checksums: dict[str, str] = {}
    for script, digest in value.items():
        if (
            not isinstance(script, str)
            or script.startswith("/")
            or ".." in Path(script).parts
            or not script.endswith(".sh")
            or not isinstance(digest, str)
            or not DIGEST_RE.fullmatch(digest)
        ):
            raise NodeFilesError("NODE_FILES_CHECKSUM_INVALID")
        path = (bundle / script).resolve()
        if not _inside(path, bundle) or not path.is_file():
            raise NodeFilesError("NODE_FILES_CHECKSUM_TARGET_NOT_FOUND", script)
        checksums[script] = digest
    return checksums


def _verify_checksums(
    bundle: Path, stages: list[dict[str, Any]], checksums: dict[str, str]
) -> dict[str, Any]:
    entries: list[dict[str, Any]] = []
    mismatches: list[dict[str, str]] = []
    seen: set[str] = set()
    for stage in stages:
        script = stage["script"]
        if script in seen:
            continue
        seen.add(script)
        expected = stage["expected_sha256"] or checksums.get(script)
        actual = _digest(stage["path"])
        entries.append(
            {
                "script": script,
                "expected_sha256": expected,
                "actual_sha256": actual,
                "ok": expected is None or expected == actual,
            }
        )
        if expected is not None and expected != actual:
            mismatches.append(
                {"script": script, "expected_sha256": expected, "actual_sha256": actual}
            )
    for script, expected in checksums.items():
        if script in seen:
            continue
        path = (bundle / script).resolve()
        actual = _digest(path)
        entries.append(
            {
                "script": script,
                "expected_sha256": expected,
                "actual_sha256": actual,
                "ok": expected == actual,
            }
        )
        if expected != actual:
            mismatches.append(
                {"script": script, "expected_sha256": expected, "actual_sha256": actual}
            )
    return {"ok": not mismatches, "entries": entries, "mismatches": mismatches}


def _validate_env(value: Any) -> dict[str, str]:
    if value is None:
        return {}
    if not isinstance(value, dict) or len(value) > 64:
        raise NodeFilesError("NODE_FILES_ENV_INVALID")
    environment: dict[str, str] = {}
    for key, item in value.items():
        if not isinstance(key, str) or not ENV_KEY.fullmatch(key):
            raise NodeFilesError("NODE_FILES_ENV_INVALID")
        if not isinstance(item, str) or len(item) > 4096 or "\x00" in item:
            raise NodeFilesError("NODE_FILES_ENV_INVALID")
        environment[key] = item
    return environment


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
        expected_sha256 = entry.get("sha256")
        if expected_sha256 is not None and (
            not isinstance(expected_sha256, str) or not DIGEST_RE.fullmatch(expected_sha256)
        ):
            raise NodeFilesError("NODE_FILES_CHECKSUM_INVALID")
        timeout = entry.get("timeout_seconds", 600)
        if not isinstance(timeout, int) or not 1 <= timeout <= MAX_TIMEOUT:
            raise NodeFilesError("NODE_FILES_TIMEOUT_INVALID")
        if stages and PHASES.index(phase) < PHASES.index(stages[-1]["phase"]):
            raise NodeFilesError("NODE_FILES_PHASE_ORDER_INVALID")
        repairs = _validate_repairs(entry.get("on_failure"), bundle)
        rollback = _validate_rollback(entry.get("rollback"), bundle)
        stages.append(
            {
                "phase": phase,
                "script": script,
                "path": path,
                "args": list(arguments),
                "timeout_seconds": timeout,
                "expected_sha256": expected_sha256,
                "repairs": repairs,
                "rollback": rollback,
            }
        )
    return stages


def _validate_repairs(value: Any, bundle: Path) -> list[dict[str, Any]]:
    """Repair hooks are explicit bundle scripts, never commands invented at runtime."""
    if value is None:
        return []
    if not isinstance(value, list) or len(value) > MAX_REPAIRS:
        raise NodeFilesError("NODE_FILES_REPAIR_INVALID")
    repairs: list[dict[str, Any]] = []
    for entry in value:
        if not isinstance(entry, dict):
            raise NodeFilesError("NODE_FILES_REPAIR_INVALID")
        script = entry.get("script")
        if not isinstance(script, str) or not script.endswith(".sh"):
            raise NodeFilesError("NODE_FILES_REPAIR_INVALID")
        if script.startswith("/") or ".." in Path(script).parts:
            raise NodeFilesError("NODE_FILES_REPAIR_INVALID")
        path = (bundle / script).resolve()
        if not _inside(path, bundle) or not path.is_file():
            raise NodeFilesError("NODE_FILES_REPAIR_INVALID")
        arguments = entry.get("args", [])
        if not isinstance(arguments, list) or not all(
            isinstance(item, str) and len(item) <= 4096 for item in arguments
        ):
            raise NodeFilesError("NODE_FILES_REPAIR_INVALID")
        timeout = entry.get("timeout_seconds", 300)
        if not isinstance(timeout, int) or not 1 <= timeout <= MAX_TIMEOUT:
            raise NodeFilesError("NODE_FILES_REPAIR_INVALID")
        repairs.append(
            {
                "script": script,
                "path": path,
                "args": list(arguments),
                "timeout": timeout,
            }
        )
    return repairs


def _validate_rollback(value: Any, bundle: Path) -> dict[str, Any] | None:
    """An explicit inverse script for one stage; never inferred."""
    if value is None:
        return None
    if not isinstance(value, dict):
        raise NodeFilesError("NODE_FILES_ROLLBACK_INVALID")
    entry = {
        "phase": "rollback",
        "script": value.get("script"),
        "args": value.get("args", []),
        "timeout_seconds": value.get("timeout_seconds", 300),
    }
    repairs = _validate_repairs([entry], bundle)
    return repairs[0]


def _remember(agent: str, **fields: Any) -> str | None:
    try:
        return remember_experience(agent, **fields)["id"]
    except Exception:  # memory must never block node recovery
        return None


def _suggest(agent: str, signature: str | None) -> list[dict[str, Any]]:
    try:
        return suggest_fixes(agent, signature)
    except Exception:
        return []


def _learn(agent: str, signature: str | None, script: str, succeeded: bool) -> None:
    if not signature:
        return
    try:
        learn_fix(agent, signature, script, succeeded)
    except Exception:
        return


def _validate_preflight(value: Any) -> dict[str, Any]:
    if value is None:
        return {}
    if not isinstance(value, dict):
        raise NodeFilesError("NODE_FILES_PREFLIGHT_INVALID")
    allowed = {
        "commands",
        "paths",
        "min_free_disk_gb",
        "kernel_modules",
        "systemd_units",
    }
    if set(value) - allowed:
        raise NodeFilesError("NODE_FILES_PREFLIGHT_INVALID")
    checks: dict[str, Any] = {}
    for key in ("commands", "paths", "kernel_modules", "systemd_units"):
        items = value.get(key, [])
        if not isinstance(items, list) or len(items) > MAX_PREFLIGHT_ITEMS:
            raise NodeFilesError("NODE_FILES_PREFLIGHT_INVALID")
        normalized: list[str] = []
        for item in items:
            if not isinstance(item, str) or not item.strip() or len(item) > 256:
                raise NodeFilesError("NODE_FILES_PREFLIGHT_INVALID")
            if key == "commands" and not COMMAND_NAME.fullmatch(item):
                raise NodeFilesError("NODE_FILES_PREFLIGHT_INVALID")
            if key == "paths" and not item.startswith("/"):
                raise NodeFilesError("NODE_FILES_PREFLIGHT_INVALID")
            normalized.append(item)
        if normalized:
            checks[key] = normalized
    minimum = value.get("min_free_disk_gb")
    if minimum is not None:
        if not isinstance(minimum, (int, float)) or not 0 <= minimum <= 10_000:
            raise NodeFilesError("NODE_FILES_PREFLIGHT_INVALID")
        checks["min_free_disk_gb"] = float(minimum)
    return checks


def _systemd_unit_present(unit: str) -> bool:
    roots = (
        Path("/etc/systemd/system"),
        Path("/lib/systemd/system"),
        Path("/usr/lib/systemd/system"),
    )
    names = (unit, f"{unit}.service") if not unit.endswith(".service") else (unit,)
    return any((root / name).exists() for root in roots for name in names)


def preflight_report(bundle: Path, value: Any) -> dict[str, Any]:
    """Read-only host checks declared by the manifest. Never modifies the host."""
    checks = _validate_preflight(value)
    results: list[dict[str, Any]] = []

    def add(kind: str, name: str, ok: bool, detail: str) -> None:
        results.append({"kind": kind, "name": name, "ok": ok, "detail": detail})

    for command in checks.get("commands", []):
        found = shutil.which(command)
        add("command", command, found is not None, found or "not found on PATH")
    for item in checks.get("paths", []):
        path = Path(item)
        add("path", item, path.exists(), "present" if path.exists() else "missing")
    minimum = checks.get("min_free_disk_gb")
    if minimum is not None:
        free = shutil.disk_usage("/").free / (1024**3)
        add(
            "disk",
            "/",
            free >= minimum,
            f"{free:.1f} GiB free, {minimum:.1f} GiB required",
        )
    for module in checks.get("kernel_modules", []):
        path = Path("/sys/module") / module.replace("-", "_")
        add("kernel_module", module, path.is_dir(), str(path))
    for unit in checks.get("systemd_units", []):
        add("systemd_unit", unit, _systemd_unit_present(unit), "unit file present")
    missing = [item for item in results if not item["ok"]]
    return {
        "status": "succeeded" if not missing else "failed",
        "ok": not missing,
        "checks": results,
        "missing": missing,
        "bundle_dir": str(bundle),
        "side_effects": False,
    }


def syntax_report(stages: list[dict[str, Any]]) -> dict[str, Any]:
    """Parse every declared shell script without executing it.

    A syntax error is a bundle defect, not a node failure, so it is detected
    before the first stage runs. Repair and rollback scripts are included.
    """

    scripts: list[dict[str, Any]] = []
    seen: set[str] = set()
    for stage in stages:
        candidates = [stage] + list(stage.get("repairs") or [])
        rollback = stage.get("rollback")
        if rollback:
            candidates.append(rollback)
        for item in candidates:
            path = item["path"]
            key = str(path)
            if key in seen:
                continue
            seen.add(key)
            try:
                completed = subprocess.run(
                    ["bash", "-n", key],
                    capture_output=True,
                    text=True,
                    timeout=30,
                    env={"PATH": os.environ.get("PATH", "/usr/bin:/bin"), "LANG": "C"},
                )
            except (OSError, subprocess.TimeoutExpired) as exc:
                scripts.append(
                    {
                        "script": item["script"],
                        "ok": False,
                        "detail": str(exc)[:200],
                    }
                )
                continue
            detail = (completed.stderr or "").strip()[-400:]
            scripts.append(
                {
                    "script": item["script"],
                    "ok": completed.returncode == 0,
                    "detail": detail,
                }
            )
    return {
        "ok": all(item["ok"] for item in scripts),
        "scripts": scripts,
    }


def _drain_limited(stream: Any, limit: int) -> tuple[str, bool]:
    """Read a child pipe to EOF while retaining only the first `limit` chars.

    Draining after the cap is mandatory: stopping would block the child on a
    full pipe and turn a noisy script into a timeout instead of a truncation.
    """
    chunks: list[str] = []
    total = 0
    truncated = False
    while True:
        chunk = stream.read(8192)
        if not chunk:
            break
        total += len(chunk)
        if len("".join(chunks)) < limit:
            remaining = limit - sum(len(item) for item in chunks)
            if remaining > 0:
                chunks.append(chunk[:remaining])
        if total > limit:
            truncated = True
    if truncated:
        chunks.append("\n...[truncated]")
    return "".join(chunks), truncated


def _run(
    path: Path,
    cwd: Path,
    args: list[str],
    timeout: int,
    extra_environment: dict[str, str],
) -> dict[str, Any]:
    started = time.monotonic()
    environment = {
        "PATH": os.environ.get(
            "PATH", "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"
        ),
        "NODE_FILES_ROOT": str(cwd),
        "HOME": os.environ.get("HOME", "/root"),
        "LANG": "C.UTF-8",
    }
    environment.update(extra_environment)
    process = subprocess.Popen(
        ["/bin/bash", "-euo", "pipefail", str(path), *args],
        cwd=str(cwd),
        env=environment,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        start_new_session=True,
    )
    stdout_box: dict[str, Any] = {}
    stderr_box: dict[str, Any] = {}

    def drain(stream: Any, box: dict[str, Any]) -> None:
        text, truncated = _drain_limited(stream, MAX_OUTPUT)
        box["text"] = text
        box["truncated"] = truncated

    stdout_thread = threading.Thread(
        target=drain, args=(process.stdout, stdout_box), daemon=True
    )
    stderr_thread = threading.Thread(
        target=drain, args=(process.stderr, stderr_box), daemon=True
    )
    stdout_thread.start()
    stderr_thread.start()
    timed_out = False
    try:
        process.wait(timeout=timeout)
    except subprocess.TimeoutExpired:
        timed_out = True
        os.killpg(process.pid, signal.SIGKILL)
        process.wait()
    stdout_thread.join(timeout=5)
    stderr_thread.join(timeout=5)
    stdout = stdout_box.get("text", "")
    stderr = stderr_box.get("text", "")
    truncated = bool(stdout_box.get("truncated") or stderr_box.get("truncated"))
    if timed_out:
        return {
            "status": "failed",
            "error_code": "NODE_FILES_TIMEOUT",
            "exit_code": None,
            "stdout": stdout,
            "stderr": stderr,
            "stdout_truncated": truncated,
            "duration_seconds": round(time.monotonic() - started, 3),
        }
    return {
        "status": "succeeded" if process.returncode == 0 else "failed",
        "error_code": None if process.returncode == 0 else "NODE_FILES_STAGE_FAILED",
        "exit_code": process.returncode,
        "stdout": stdout,
        "stderr": stderr,
        "stdout_truncated": truncated,
        "duration_seconds": round(time.monotonic() - started, 3),
    }


def execute(payload: dict[str, Any], agent: str = "eph") -> dict[str, Any]:
    bundle = _resolve_bundle(payload)
    raw_stages = payload.get("stages")
    preflight_value = payload.get("preflight")
    manifest_used = None
    auto_discover = payload.get("auto_discover") is True
    discovered = False
    document: dict[str, Any] = {}
    if raw_stages is None:
        try:
            document = _load_manifest_document(bundle, _manifest_value(payload))
        except NodeFilesError as exc:
            if not auto_discover or exc.code != "NODE_FILES_STAGES_REQUIRED":
                raise
            document = {}
        raw_stages = document.get("stages")
        if preflight_value is None:
            preflight_value = document.get("preflight")
        manifest_used = _manifest_value(payload)
        if not (isinstance(manifest_used, str) and manifest_used):
            manifest_used = "manifest.yaml" if document else None
    if raw_stages is None and auto_discover:
        raw_stages = discover_stages(bundle)["stages"]
        discovered = True
    stages = _validate_stages(raw_stages, bundle)
    checksums = _validate_checksums(bundle, document)
    integrity = _verify_checksums(bundle, stages, checksums)
    preflight = preflight_report(bundle, preflight_value)
    environment = _validate_env(payload.get("env"))
    resume = bool(payload.get("resume", True))
    dry_run = bool(payload.get("dry_run", False))
    auto_repair = bool(payload.get("auto_repair", False))
    rollback_on_failure = bool(payload.get("rollback_on_failure", False))
    if dry_run:
        return {
            "status": "planned",
            "error_code": None,
            "manifest": manifest_used,
            "auto_discovered": discovered,
            "integrity": integrity,
            "preflight": preflight,
            "preflight_ok": preflight["ok"],
            "syntax": syntax_report(stages),
            "stages": [
                {
                    "phase": stage["phase"],
                    "script": stage["script"],
                    "timeout_seconds": stage["timeout_seconds"],
                    "sha256": _digest(stage["path"]),
                    "expected_sha256": stage["expected_sha256"],
                    "repair_scripts": [item["script"] for item in stage["repairs"]],
                    "rollback_script": stage["rollback"]["script"] if stage["rollback"] else None,
                }
                for stage in stages
            ],
            "side_effects": False,
        }
    if not integrity["ok"]:
        return {
            "status": "failed",
            "error_code": "NODE_FILES_DIGEST_MISMATCH",
            "integrity": integrity,
            "manifest": manifest_used,
            "auto_discovered": discovered,
            "side_effects": False,
        }
    syntax = syntax_report(stages)
    if not syntax["ok"]:
        return {
            "status": "failed",
            "error_code": "NODE_FILES_SYNTAX_INVALID",
            "syntax": syntax,
            "manifest": manifest_used,
            "integrity": integrity,
            "side_effects": False,
        }
    if not preflight["ok"]:
        return {
            "status": "blocked",
            "error_code": "NODE_FILES_PREFLIGHT_FAILED",
            "integrity": integrity,
            "preflight": preflight,
            "manifest": manifest_used,
            "side_effects": False,
        }
    state = _load_state() if resume else {}
    bundle_scope = hashlib.sha256(str(bundle).encode("utf-8")).hexdigest()[:16]
    results: list[dict[str, Any]] = []
    completed: list[tuple[dict[str, Any], str, str]] = []
    for stage in stages:
        digest = _digest(stage["path"])
        key = f"{agent}:{bundle_scope}:{stage['phase']}:{stage['script']}:{digest}"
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
            _remember(
                agent,
                action="node_files.execute",
                outcome="skipped",
                phase=stage["phase"],
                script=stage["script"],
                sha256=digest,
                detail="already succeeded",
            )
            completed.append((stage, digest, key))
            continue
        outcome = _run(
            stage["path"],
            bundle,
            stage["args"],
            stage["timeout_seconds"],
            environment,
        )
        result = {
            "phase": stage["phase"],
            "script": stage["script"],
            "sha256": digest,
            **outcome,
        }
        results.append(result)
        if outcome["status"] != "succeeded":
            signature = failure_signature(
                outcome["error_code"], outcome["stderr"], outcome["exit_code"], stage["script"]
            )
            result["signature"] = signature
            result["memory_id"] = _remember(
                agent,
                action="node_files.execute",
                outcome="failed",
                phase=stage["phase"],
                script=stage["script"],
                sha256=digest,
                exit_code=outcome["exit_code"],
                error_code=outcome["error_code"],
                signature=signature,
                duration_seconds=outcome["duration_seconds"],
                detail=outcome["stderr"][-2000:],
            )
            repairs: list[dict[str, Any]] = []
            repaired = False
            quarantined: list[str] = []
            if auto_repair and stage["repairs"]:
                by_script = {repair["script"]: repair for repair in stage["repairs"]}
                ranked = rank_repairs(agent, signature, list(by_script))
                quarantined = ranked["quarantined"]
                for repair in [by_script[name] for name in ranked["ordered"]]:
                    repair_outcome = _run(
                        repair["path"],
                        bundle,
                        repair["args"],
                        repair["timeout"],
                        environment,
                    )
                    repair_result = {
                        "script": repair["script"],
                        **repair_outcome,
                        "memory_id": _remember(
                            agent,
                            action="node_files.repair",
                            outcome=repair_outcome["status"],
                            phase=stage["phase"],
                            script=stage["script"],
                            sha256=_digest(repair["path"]),
                            exit_code=repair_outcome["exit_code"],
                            error_code=repair_outcome["error_code"],
                            signature=signature,
                            repair_script=repair["script"],
                            duration_seconds=repair_outcome["duration_seconds"],
                            detail=repair_outcome["stderr"][-2000:],
                        ),
                    }
                    repairs.append(repair_result)
                    _learn(
                        agent,
                        signature,
                        repair["script"],
                        repair_outcome["status"] == "succeeded",
                    )
                    if repair_outcome["status"] == "succeeded":
                        retry = _run(
                            stage["path"],
                            bundle,
                            stage["args"],
                            stage["timeout_seconds"],
                            environment,
                        )
                        retry_result = {
                            "phase": stage["phase"],
                            "script": stage["script"],
                            "sha256": digest,
                            "attempt": 2,
                            **retry,
                        }
                        retry_result["memory_id"] = _remember(
                            agent,
                            action="node_files.execute",
                            outcome=retry["status"],
                            phase=stage["phase"],
                            script=stage["script"],
                            sha256=digest,
                            exit_code=retry["exit_code"],
                            error_code=retry["error_code"],
                            signature=signature,
                            repair_script=repair["script"],
                            attempt=2,
                            duration_seconds=retry["duration_seconds"],
                            detail=retry["stderr"][-2000:],
                        )
                        results.append(retry_result)
                        if retry["status"] == "succeeded":
                            state[key] = "succeeded"
                            _save_state(state)
                            result["diagnosis"] = {
                                "signature": signature,
                                "suggested_repairs": _suggest(agent, signature),
                                "repair_attempts": repairs,
                                "quarantined_repairs": quarantined,
                                "recovered": True,
                            }
                            repaired = True
                            break
                        result = retry_result
                        break
            result["diagnosis"] = {
                "signature": signature,
                "suggested_repairs": _suggest(agent, signature),
                "repair_attempts": repairs,
                "quarantined_repairs": quarantined,
                "recovered": repaired,
            }
            if repaired:
                completed.append((stage, digest, key))
                continue
            rollbacks: list[dict[str, Any]] = []
            rollback_failed = False
            if rollback_on_failure:
                candidates: list[tuple[dict[str, Any], str, str]] = []
                if stage["rollback"]:
                    candidates.append((stage, digest, key))
                candidates.extend(reversed(completed))
                for candidate, candidate_digest, candidate_key in candidates:
                    hook = candidate["rollback"]
                    if not hook:
                        continue
                    rollback_outcome = _run(
                        hook["path"],
                        bundle,
                        hook["args"],
                        hook["timeout"],
                        environment,
                    )
                    rollbacks.append(
                        {
                            "phase": candidate["phase"],
                            "script": candidate["script"],
                            "rollback_script": hook["script"],
                            **rollback_outcome,
                            "memory_id": _remember(
                                agent,
                                action="node_files.rollback",
                                outcome=rollback_outcome["status"],
                                phase=candidate["phase"],
                                script=candidate["script"],
                                sha256=candidate_digest,
                                exit_code=rollback_outcome["exit_code"],
                                error_code=rollback_outcome["error_code"],
                                signature=signature,
                                repair_script=hook["script"],
                                duration_seconds=rollback_outcome["duration_seconds"],
                                detail=rollback_outcome["stderr"][-2000:],
                            ),
                        }
                    )
                    if rollback_outcome["status"] == "succeeded":
                        state.pop(candidate_key, None)
                    else:
                        rollback_failed = True
                if rollbacks:
                    _save_state(state)
            _save_state(state)
            response: dict[str, Any] = {
                "status": "failed",
                "error_code": result["error_code"],
                "preflight": preflight,
                "failed_stage": stage["script"],
                "signature": signature,
                "diagnosis": result["diagnosis"],
                "stages": results,
                "manifest": manifest_used,
                "auto_discovered": discovered,
                "side_effects": True,
            }
            if rollbacks:
                response["rollbacks"] = rollbacks
                response["rolled_back"] = not rollback_failed
                response["status"] = "failed" if rollback_failed else "rolled_back"
                if rollback_failed:
                    response["error_code"] = "NODE_FILES_ROLLBACK_FAILED"
            return response
        completed.append((stage, digest, key))
        result["memory_id"] = _remember(
            agent,
            action="node_files.execute",
            outcome="succeeded",
            phase=stage["phase"],
            script=stage["script"],
            sha256=digest,
            exit_code=outcome["exit_code"],
            duration_seconds=outcome["duration_seconds"],
        )
        state[key] = "succeeded"
        _save_state(state)
    return {
        "status": "succeeded",
        "error_code": None,
        "preflight": preflight,
        "stages": results,
        "manifest": manifest_used,
        "auto_discovered": discovered,
        "side_effects": True,
    }


def _phase_hint(name: str) -> str | None:
    lowered = name.lower()
    if "preinit" in lowered or lowered.startswith(("disk_", "prepare_partition")):
        return "preinit"
    if "prekubeadm" in lowered:
        return "prekubeadm"
    if "postkubeadm" in lowered:
        return "postkubeadm"
    if "finalize" in lowered:
        return "finalize"
    return None


def _sensitive(name: str) -> bool:
    lowered = name.lower()
    return (
        lowered.endswith((".key", ".pem", ".p12", ".pfx"))
        or lowered in ("id_rsa", "id_ed25519", "authorized_keys")
        or lowered.startswith(("id_rsa", "id_ed25519"))
        or "kms" in lowered
    )


DISCOVERY_PHASES: tuple[tuple[str, tuple[str, ...]], ...] = (
    (
        "preinit",
        ("preinit", "prepare_cloud_init", "disk_partition", "prepare_partition", "cloud_init"),
    ),
    (
        "prekubeadm",
        (
            "prekubeadm",
            "pre_kubeadm",
            "etcd",
            "kube-apiserver",
            "kube-controller-manager",
            "kube-scheduler",
        ),
    ),
    (
        "postkubeadm",
        (
            "postkubeadm",
            "post_kubeadm",
            "configure_network",
            "configure_dns",
            "haproxy",
            "registry",
            "sys_tuning",
            "kernel",
            "kubelet",
            "kubeadm_config",
        ),
    ),
    ("finalize", ("finalize", "report_postkubeadm", "restart_cr", "cleanup")),
)
DISCOVERY_DIR_PHASES = {
    "preinit": "preinit",
    "prekubeadm": "prekubeadm",
    "postkubeadm": "postkubeadm",
    "finalize": "finalize",
}


def _discovery_phase(relative: str) -> str | None:
    lowered = relative.lower()
    name = lowered.rsplit("/", 1)[-1]
    if (
        name.endswith((".repair.sh", "_repair.sh"))
        or "/repair/" in lowered
        or "/rollback/" in lowered
    ):
        return None
    if name.startswith(("finalize", "report_postkubeadm")):
        return "finalize"
    for phase, keywords in DISCOVERY_PHASES:
        if any(keyword in name for keyword in keywords):
            return phase
    for part in lowered.split("/")[:-1]:
        for prefix, phase in DISCOVERY_DIR_PHASES.items():
            if part.startswith(prefix):
                return phase
    return None


def discover_stages(bundle: Path) -> dict[str, Any]:
    """Propose an ordered manifest from recognizable script names.

    Read-only. Discovery is deliberately conservative: a script must carry a
    known phase keyword or sit under a phase directory, and repair, rollback and
    credential-looking files are never proposed. Operators can review this
    proposal through inspect or dry_run before granting ``auto_discover``.
    """
    phases: dict[str, list[dict[str, Any]]] = {phase: [] for phase, _ in DISCOVERY_PHASES}
    skipped: list[dict[str, str]] = []
    candidates = []
    for path in bundle.rglob("*.sh"):
        resolved = path.resolve()
        if _inside(resolved, bundle) and resolved.is_file():
            relative = resolved.relative_to(bundle).as_posix()
            candidates.append((relative.count("/"), relative, resolved))
    for _, relative, _resolved in sorted(candidates):
        if _sensitive(relative.rsplit("/", 1)[-1]):
            skipped.append({"script": relative, "reason": "sensitive name"})
            continue
        phase = _discovery_phase(relative)
        if phase is None:
            skipped.append({"script": relative, "reason": "unrecognized phase"})
            continue
        phases[phase].append(
            {
                "phase": phase,
                "script": relative,
                "timeout_seconds": 600,
                "discovered": True,
            }
        )
    stages = [stage for phase, _ in DISCOVERY_PHASES for stage in phases[phase]]
    return {
        "status": "succeeded" if stages else "failed",
        "stages": stages,
        "script_count": sum(len(items) for items in phases.values()),
        "skipped": skipped,
        "side_effects": False,
    }


def preflight(payload: dict[str, Any]) -> dict[str, Any]:
    """Validate declared host prerequisites without running any stage."""
    bundle = _resolve_bundle(payload)
    value = payload.get("preflight")
    if value is None:
        try:
            value = _load_manifest_document(bundle, _manifest_value(payload)).get("preflight")
        except NodeFilesError as exc:
            if exc.code != "NODE_FILES_STAGES_REQUIRED":
                raise
    report = preflight_report(bundle, value)
    report["declared"] = bool(value)
    return report


def inspect_bundle(payload: dict[str, Any]) -> dict[str, Any]:
    """List scripts without executing them. Read-only evidence for operators."""
    bundle = _resolve_bundle(payload)
    scripts: list[dict[str, Any]] = []
    for path in sorted(bundle.rglob("*.sh")):
        resolved = path.resolve()
        if not _inside(resolved, bundle) or not resolved.is_file():
            continue
        relative = resolved.relative_to(bundle).as_posix()
        scripts.append(
            {
                "script": relative,
                "sha256": _digest(resolved),
                "size_bytes": resolved.stat().st_size,
                "executable": os.access(resolved, os.X_OK),
                "suggested_phase": _phase_hint(relative.rsplit("/", 1)[-1]),
                "sensitive_name": _sensitive(relative.rsplit("/", 1)[-1]),
            }
        )
        if len(scripts) >= 500:
            break
    manifest_name = None
    for candidate in MANIFEST_NAMES:
        if (bundle / candidate).is_file():
            manifest_name = candidate
            break
    stages = None
    error = None
    checksum_count = 0
    checksum_ok = None
    document: dict[str, Any] = {}
    try:
        document = _load_manifest_document(bundle, _manifest_value(payload))
        raw_stages = document.get("stages")
        staged = _validate_stages(raw_stages, bundle)
        checksums = _validate_checksums(bundle, document)
        checksum_count = len(checksums)
        checksum_ok = _verify_checksums(bundle, staged, checksums)["ok"]
        stages = raw_stages
    except NodeFilesError as exc:
        if exc.code not in ("NODE_FILES_STAGES_REQUIRED", "NODE_FILES_MANIFEST_NOT_FOUND"):
            error = exc.code
    proposal = discover_stages(bundle)
    return {
        "status": "succeeded" if error is None else "failed",
        "error_code": error,
        "bundle_dir": str(bundle),
        "manifest": manifest_name,
        "scripts": scripts,
        "script_count": len(scripts),
        "declared_stages": len(stages) if isinstance(stages, list) else 0,
        "checksum_count": checksum_count,
        "checksum_ok": checksum_ok,
        "discovered_stages": len(proposal["stages"]),
        "proposed_stages": proposal["stages"],
        "discovery_skipped": proposal["skipped"],
        "side_effects": False,
    }
