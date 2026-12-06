#!/usr/bin/env python3
"""Run an EPH node-files-only worker against the Rust Agent runtime API.

This is the constrained sibling of :mod:`apps.eph_agent.main`: it keeps the
Python Agent boundary, uses a bearer enrollment token instead of an in-cluster
mTLS identity, and only executes the node-files surface plus Agent memory.

Usage:

    python -m apps.eph_agent.runtime_worker \
        --base-url http://127.0.0.1:18080 \
        --node-id <uuid> \
        --token-file /var/lib/ai-agent-stack/eph.token

The node is enrolled with only the capabilities printed below, so the server
will never hand it an Ironic, CAPI or network command it cannot execute.
"""

from __future__ import annotations

import argparse
import json
import logging
import os
import signal
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
from datetime import UTC, datetime
from typing import Any

from packages.agent_memory_actions import handle as handle_agent_memory
from packages.node_files_runner import MANIFEST_NAMES, NodeFilesError, resolve_image_bundle
from packages.node_files_runner import execute as execute_node_files
from packages.node_files_runner import inspect_bundle as inspect_node_files
from packages.node_files_runner import preflight as preflight_node_files

LOG = logging.getLogger("eph-node-files-worker")
CAPABILITIES = [
    "eph.node_files.diagnose",
    "eph.node_files.inspect",
    "eph.node_files.preflight",
    "eph.node_files.execute",
    "eph.memory.recall",
    "eph.memory.stats",
    "eph.memory.export",
    "eph.memory.import",
    "eph.memory.forget",
    "eph.memory.prune",
]
MEMORY_ACTIONS = frozenset(
    {capability for capability in CAPABILITIES if ".memory." in capability}
    | {"eph.node_files.diagnose"}
)


class WorkerError(RuntimeError):
    pass


def installed_bundle_digests(bundle_root: str) -> list[str]:
    """List the reviewed bundles the node image actually carries."""
    if not bundle_root:
        return []
    digests: list[str] = []
    try:
        entries = os.scandir(bundle_root)
    except OSError:
        return digests
    with entries:
        for entry in entries:
            name = entry.name.lower()
            if len(name) != 64 or any(ch not in "0123456789abcdef" for ch in name):
                continue
            if not entry.is_dir(follow_symlinks=False):
                continue
            bundle = os.path.join(entry.path, "")
            if any(os.path.isfile(os.path.join(bundle, manifest)) for manifest in MANIFEST_NAMES):
                digests.append(name)
    return sorted(digests)


def local_bundle_payload(payload: dict[str, Any], bundle_root: str) -> dict[str, Any]:
    """Resolve a command to the bundle baked into the host or appliance image."""
    if not bundle_root:
        return payload
    bundle = resolve_image_bundle(payload, bundle_root)
    prepared = dict(payload)
    prepared["bundle_dir"] = str(bundle)
    prepared.pop("bundle_url", None)
    prepared.pop("bundle_ticket", None)
    return prepared


def execute(
    action: str, payload: dict[str, Any], bundle_root: str = ""
) -> dict[str, Any]:
    """Run one supported action and return the Agent result envelope."""
    if not isinstance(payload, dict):
        return _failed("PAYLOAD_INVALID", "payload must be a JSON object")
    try:
        if action.startswith("eph.node_files."):
            payload = local_bundle_payload(payload, bundle_root)
        if action == "eph.node_files.inspect":
            return inspect_node_files(payload)
        if action == "eph.node_files.preflight":
            return preflight_node_files(payload)
        if action == "eph.node_files.execute":
            return execute_node_files(payload, agent="eph")
        if action in MEMORY_ACTIONS:
            response = handle_agent_memory("eph", action, payload)
            if response is not None:
                return response
        return _failed(
            "COMMAND_NOT_SUPPORTED_BY_NODE_FILES_WORKER",
            f"This worker does not implement {action}.",
        )
    except NodeFilesError as exc:
        return _failed(exc.code, exc.detail)
    except (OSError, ValueError, KeyError) as exc:
        return _failed("NODE_FILES_WORKER_FAILED", f"{type(exc).__name__}: {exc}")


def _failed(code: str, detail: str) -> dict[str, Any]:
    return {
        "status": "failed",
        "error_code": code,
        "output": {"detail": detail},
        "side_effects": False,
    }


class RuntimeClient:
    def __init__(
        self,
        base_url: str,
        node_id: str,
        token: str,
        bundle_root: str = "",
        timeout: float = 30,
        capabilities: list[str] | None = None,
        agent_version: str = "eph-node-files-1.0.0",
    ) -> None:
        parsed = urllib.parse.urlparse(base_url)
        if parsed.scheme not in ("http", "https") or not parsed.netloc:
            raise WorkerError("base URL must be absolute HTTP(S)")
        self.base_url = base_url.rstrip("/")
        self.node_id = node_id
        self.token = token
        self.bundle_root = bundle_root
        self.timeout = timeout
        self.capabilities = list(capabilities) if capabilities is not None else CAPABILITIES
        self.agent_version = agent_version

    def post(self, path: str, body: dict[str, Any], lease: str | None = None) -> dict[str, Any]:
        headers = {"Authorization": f"Bearer {self.token}", "Content-Type": "application/json"}
        if lease:
            headers["X-Agent-Lease"] = lease
        request = urllib.request.Request(
            f"{self.base_url}{path}",
            data=json.dumps(body).encode("utf-8"),
            headers=headers,
            method="POST",
        )
        try:
            with urllib.request.urlopen(request, timeout=self.timeout) as response:
                document = json.load(response)
        except urllib.error.HTTPError as exc:
            detail = exc.read().decode("utf-8", "replace")[:500]
            raise WorkerError(f"HTTP {exc.code} {path}: {detail}") from exc
        except (urllib.error.URLError, OSError, ValueError) as exc:
            raise WorkerError(f"{path}: {exc}") from exc
        if not isinstance(document, dict):
            raise WorkerError(f"{path}: response is not an object")
        return document

    def heartbeat(self) -> None:
        body = {
            "node_id": self.node_id,
            "agent_version": self.agent_version,
            "capabilities": self.capabilities,
        }
        if self.bundle_root:
            body["bundle_digests"] = installed_bundle_digests(self.bundle_root)
        self.post("/api/v1/agent-runtime/heartbeat/", body)

    def poll(self) -> dict[str, Any] | None:
        document = self.post(
            "/api/v1/agent-runtime/commands/poll/",
            {"node_id": self.node_id, "capabilities": self.capabilities},
        )
        command = document.get("command")
        if command is None:
            return None
        if not isinstance(command, dict):
            raise WorkerError("poll returned a non-object command")
        return command

    def report(self, command: dict[str, Any], outcome: dict[str, Any]) -> None:
        status = outcome.get("status")
        succeeded = status in ("succeeded", "planned")
        error = None
        if not succeeded:
            error = {
                "code": outcome.get("error_code") or "COMMAND_FAILED",
                "detail": str((outcome.get("output") or {}).get("detail", ""))[:2000],
            }
        body = {
            "node_id": self.node_id,
            "outcome": "succeeded" if succeeded else "failed",
            "result": outcome if succeeded else {},
        }
        if error is not None:
            body["error"] = error
        self.post(
            f"/api/v1/agent-runtime/commands/{command['id']}/result/",
            body,
            lease=command.get("lease_token"),
        )


def run_once(client: RuntimeClient, bundle_root: str = "") -> bool:
    client.heartbeat()
    command = client.poll()
    if command is None:
        return False
    started = datetime.now(UTC)
    action = str(command.get("action") or command.get("command_type") or "")
    payload = command.get("payload")
    LOG.info("executing %s (%s)", action, command.get("id"))
    outcome = execute(
        action, payload if isinstance(payload, dict) else {}, bundle_root
    )
    elapsed = (datetime.now(UTC) - started).total_seconds()
    outcome["duration_seconds"] = round(elapsed, 3)
    client.report(command, outcome)
    return True


def main() -> int:
    parser = argparse.ArgumentParser(prog="eph-node-files-worker")
    parser.add_argument("--base-url", default=os.environ.get("AGENT_RUNTIME_BASE_URL", ""))
    parser.add_argument("--node-id", default=os.environ.get("AGENT_NODE_ID", ""))
    parser.add_argument("--token-file", default=os.environ.get("AGENT_NODE_TOKEN_FILE", ""))
    parser.add_argument("--poll-seconds", type=float, default=2.0)
    parser.add_argument(
        "--bundle-root",
        default=os.environ.get("NODE_FILES_BUNDLE_ROOT", ""),
        help="Directory of reviewed bundles baked into the node image, keyed by sha256.",
    )
    parser.add_argument("--once", action="store_true")
    args = parser.parse_args()
    token = os.environ.get("AGENT_NODE_TOKEN", "")
    if args.token_file:
        with open(args.token_file, encoding="utf-8") as handle:
            token = handle.read().strip()
    if not args.base_url or not args.node_id or not token:
        parser.error("--base-url, --node-id and a token are required")
    if args.poll_seconds <= 0 or args.poll_seconds > 300:
        parser.error("--poll-seconds must be in (0, 300]")
    client = RuntimeClient(
        args.base_url, args.node_id, token, bundle_root=args.bundle_root
    )
    stopped = False

    def stop(_signum: int, _frame: Any) -> None:
        nonlocal stopped
        stopped = True

    signal.signal(signal.SIGTERM, stop)
    signal.signal(signal.SIGINT, stop)
    while not stopped:
        try:
            worked = run_once(client, args.bundle_root)
            if args.once:
                return 0 if worked else 1
        except (WorkerError, KeyError, TypeError, ValueError) as exc:
            LOG.error("runtime cycle failed: %s", exc)
            if args.once:
                return 1
        time.sleep(0.1 if stopped else args.poll_seconds)
    return 0


if __name__ == "__main__":
    logging.basicConfig(level=os.environ.get("LOG_LEVEL", "INFO"))
    sys.exit(main())
