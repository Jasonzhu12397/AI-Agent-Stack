#!/usr/bin/env python3
"""Run a target node-files-only worker against the Rust Agent runtime API.

This is the appliance-mode sibling of :mod:`apps.target_agent.main`: it keeps
the Python Agent boundary, enrolls with a bearer token instead of an in-cluster
mTLS identity, and only advertises the node-files and memory surface. A target
host that boots from the node image can therefore execute the bundles baked
into that image without downloading them and without exposing the wider Metal3
command surface.

Usage:

    python -m apps.target_agent.node_files_worker \
        --base-url http://127.0.0.1:18080 \
        --node-id <uuid> \
        --token-file /var/lib/ai-agent-stack/target.token \
        --bundle-root /opt/ai-agent-stack/node-files
"""

from __future__ import annotations

import argparse
import logging
import os
import signal
import time
from datetime import UTC, datetime
from typing import Any

from apps.eph_agent.runtime_worker import (
    RuntimeClient,
    WorkerError,
    _failed,
    local_bundle_payload,
)
from packages.agent_memory_actions import handle as handle_agent_memory
from packages.node_files_runner import NodeFilesError
from packages.node_files_runner import execute as execute_node_files
from packages.node_files_runner import inspect_bundle as inspect_node_files
from packages.node_files_runner import preflight as preflight_node_files

LOG = logging.getLogger("target-node-files-worker")
CAPABILITIES = [
    "target.node_files.diagnose",
    "target.node_files.inspect",
    "target.node_files.preflight",
    "target.node_files.execute",
    "target.memory.recall",
    "target.memory.stats",
    "target.memory.export",
    "target.memory.import",
    "target.memory.forget",
    "target.memory.prune",
]
MEMORY_ACTIONS = frozenset(
    {capability for capability in CAPABILITIES if ".memory." in capability}
    | {"target.node_files.diagnose"}
)


def execute(
    action: str, payload: dict[str, Any], bundle_root: str = ""
) -> dict[str, Any]:
    """Run one supported action and return the Agent result envelope."""
    if not isinstance(payload, dict):
        return _failed("PAYLOAD_INVALID", "payload must be a JSON object")
    try:
        if action.startswith("target.node_files."):
            payload = local_bundle_payload(payload, bundle_root)
        if action == "target.node_files.inspect":
            return inspect_node_files(payload)
        if action == "target.node_files.preflight":
            return preflight_node_files(payload)
        if action == "target.node_files.execute":
            return execute_node_files(payload, agent="target")
        if action in MEMORY_ACTIONS:
            response = handle_agent_memory("target", action, payload)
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
    parser = argparse.ArgumentParser(prog="target-node-files-worker")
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
        args.base_url,
        args.node_id,
        token,
        bundle_root=args.bundle_root,
        capabilities=CAPABILITIES,
        agent_version="target-node-files-1.0.0",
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
    logging.basicConfig(level=logging.INFO, format="%(asctime)s %(levelname)s %(message)s")
    raise SystemExit(main())
