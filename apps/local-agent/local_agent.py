"""Local runner: executes read-only probes on the machine it is started on.

The console can target a conversation at *the local computer*. That target is
served by this process: it enrolls as an ``AgentNode`` of type ``local_runner``,
heartbeats, leases the commands the platform queues for it and answers with real
host facts. Nothing here is a stub — the numbers come from the machine that
runs it, and the platform records the command, the lease and the result with
the same code path it uses for EPH and Target agents.

Usage (the token is printed once by ``manage.py enroll_local_runner``):

    python apps/local-agent/local_agent.py --base-url http://127.0.0.1:8000 \
        --node-id <uuid> --token-file .devdata/local-runner.token
"""

from __future__ import annotations

import argparse
import json
import os
import platform
import shutil
import subprocess
import socket
import sys
import time
import urllib.error
import urllib.request

HEARTBEAT_SECONDS = 15
POLL_SECONDS = 2
HTTP_TIMEOUT = 10


def _uptime_seconds() -> float | None:
    try:
        with open("/proc/uptime", encoding="utf-8") as handle:
            return float(handle.read().split()[0])
    except (OSError, ValueError, IndexError):
        return None


def _load_average() -> list[float] | None:
    try:
        return [round(value, 2) for value in os.getloadavg()]
    except OSError:
        return None


def execute(command_type: str, payload: dict) -> dict:
    """Run one command and return its JSON result."""

    if command_type == "local.system_info":
        return {
            "hostname": socket.gethostname(),
            "os": platform.system(),
            "release": platform.release(),
            "machine": platform.machine(),
            "cpu_count": os.cpu_count(),
            "python": platform.python_version(),
            "load_average": _load_average(),
            "uptime_seconds": _uptime_seconds(),
        }
    if command_type == "local.disk_usage":
        path = payload.get("path") or "/"
        if not isinstance(path, str) or not path.startswith("/"):
            raise ValueError("disk_usage path must be absolute")
        usage = shutil.disk_usage(path)
        return {
            "path": path,
            "total_bytes": usage.total,
            "used_bytes": usage.used,
            "free_bytes": usage.free,
        }
    raise ValueError(f"unsupported local command: {command_type}")


def _read_cpu_clock() -> tuple[int, int] | None:
    """Return cumulative (idle, total) jiffies from /proc/stat on Linux."""
    try:
        with open("/proc/stat", encoding="utf-8") as handle:
            fields = handle.readline().split()
        if not fields or fields[0] != "cpu":
            return None
        values = [int(value) for value in fields[1:]]
        idle = values[3] + (values[4] if len(values) > 4 else 0)
        return idle, sum(values)
    except (OSError, ValueError):
        return None


def _parse_quantity(value: str) -> float | None:
    """Convert a Kubernetes quantity such as 120m or 512Mi into a number."""
    if not value:
        return None
    units = {"n": 1e-9, "u": 1e-6, "m": 1e-3, "k": 1e3, "M": 1e6, "G": 1e9,
             "Ki": 1024, "Mi": 1024 ** 2, "Gi": 1024 ** 3, "Ti": 1024 ** 4}
    for suffix, multiplier in units.items():
        if value.endswith(suffix):
            try:
                return float(value[: -len(suffix)]) * multiplier
            except ValueError:
                return None
    try:
        return float(value)
    except ValueError:
        return None


def _run_json(command: list[str], timeout: int = 10) -> dict | None:
    try:
        completed = subprocess.run(
            command, capture_output=True, text=True, timeout=timeout, check=False
        )
    except (OSError, subprocess.SubprocessError):
        return None
    if completed.returncode != 0:
        return None
    try:
        return json.loads(completed.stdout)
    except json.JSONDecodeError:
        return None


def _collect_kubernetes() -> list[dict]:
    """Read node readiness and, when metrics-server is present, node usage."""
    if shutil.which("kubectl") is None:
        return []
    nodes = _run_json(["kubectl", "get", "nodes", "--output", "json"])
    if not nodes:
        return []
    usage: dict[str, dict] = {}
    top = _run_json(["kubectl", "top", "nodes", "--output", "json"])
    if top:
        for item in top.get("items") or []:
            usage[item.get("metadata", {}).get("name", "")] = item.get("usage", {}) or {}
    result = []
    for item in nodes.get("items") or []:
        name = item.get("metadata", {}).get("name", "")
        ready = any(
            condition.get("type") == "Ready" and condition.get("status") == "True"
            for condition in (item.get("status", {}) or {}).get("conditions", []) or []
        )
        cpu = _parse_quantity((usage.get(name) or {}).get("cpu", ""))
        memory = _parse_quantity((usage.get(name) or {}).get("memory", ""))
        capacity = (item.get("status", {}) or {}).get("capacity", {}) or {}
        cpu_capacity = _parse_quantity(capacity.get("cpu", ""))
        memory_capacity = _parse_quantity(capacity.get("memory", ""))
        entry = {"name": name, "status": "ready" if ready else "not_ready"}
        if cpu is not None and cpu_capacity:
            entry["cpu_pct"] = round(max(0.0, min(100.0, 100.0 * cpu / cpu_capacity)), 1)
        if memory is not None and memory_capacity:
            entry["memory_pct"] = round(max(0.0, min(100.0, 100.0 * memory / memory_capacity)), 1)
        result.append(entry)
    return result[:100]


def _read_network_counters() -> dict[str, tuple[int, int]]:
    """Return received and transmitted bytes per physical interface."""
    counters: dict[str, tuple[int, int]] = {}
    try:
        with open("/proc/net/dev", encoding="utf-8") as handle:
            lines = handle.readlines()[2:]
    except OSError:
        return counters
    for line in lines:
        name, _, rest = line.partition(":")
        name = name.strip()
        if not name or name == "lo":
            continue
        fields = rest.split()
        if len(fields) < 9:
            continue
        try:
            counters[name] = (int(fields[0]), int(fields[8]))
        except ValueError:
            continue
    return counters


def _interface_speed_mbps(name: str) -> float | None:
    try:
        with open(f"/sys/class/net/{name}/speed", encoding="utf-8") as handle:
            value = float(handle.read().strip())
    except (OSError, ValueError):
        return None
    return value if value > 0 else None


def _read_memory_percent() -> float | None:
    try:
        with open("/proc/meminfo", encoding="utf-8") as handle:
            lines = handle.readlines()
        total = available = None
        for line in lines:
            key, _, rest = line.partition(":")
            if key == "MemTotal":
                total = int(rest.split()[0])
            elif key == "MemAvailable":
                available = int(rest.split()[0])
            if total is not None and available is not None:
                break
        if total and available is not None:
            return round(100.0 * (total - available) / total, 1)
    except (OSError, ValueError):
        return None
    return None


class Runner:
    def __init__(self, base_url: str, node_id: str, token: str) -> None:
        self.base_url = base_url.rstrip("/")
        self.node_id = node_id
        self.token = token
        self.last_heartbeat = 0.0
        self.last_cpu_sample: tuple[int, int] | None = None
        self.last_network_sample: tuple[float, dict[str, tuple[int, int]]] | None = None

    def post(self, path: str, body: dict, lease: str | None = None) -> dict:
        request = urllib.request.Request(
            self.base_url + path,
            data=json.dumps(body).encode("utf-8"),
            method="POST",
            headers={
                "Content-Type": "application/json",
                "Authorization": f"Bearer {self.token}",
                **({"X-Agent-Lease": lease} if lease else {}),
            },
        )
        with urllib.request.urlopen(request, timeout=HTTP_TIMEOUT) as response:
            payload = response.read()
        return json.loads(payload) if payload else {}

    def _host_telemetry(self) -> dict:
        clock = _read_cpu_clock()
        cpu_pct = None
        if clock is not None:
            idle, total = clock
            if self.last_cpu_sample is not None:
                previous_idle, previous_total = self.last_cpu_sample
                delta_total = total - previous_total
                delta_idle = idle - previous_idle
                if delta_total > 0:
                    cpu_pct = round(max(0.0, min(100.0, 100.0 * (delta_total - delta_idle) / delta_total)), 1)
            self.last_cpu_sample = clock
        memory_pct = _read_memory_percent()
        disk_pct = None
        try:
            usage = shutil.disk_usage("/")
            if usage.total:
                disk_pct = round(100.0 * usage.used / usage.total, 1)
        except OSError:
            pass
        network_pct = None
        network_rx_bps = 0.0
        network_tx_bps = 0.0
        had_network_sample = self.last_network_sample is not None
        counters = _read_network_counters()
        now = time.monotonic()
        if counters and self.last_network_sample is not None:
            previous_at, previous = self.last_network_sample
            elapsed = now - previous_at
            if elapsed > 0:
                for name, (rx, tx) in counters.items():
                    if name not in previous:
                        continue
                    previous_rx, previous_tx = previous[name]
                    rx_bps = max(0, rx - previous_rx) / elapsed
                    tx_bps = max(0, tx - previous_tx) / elapsed
                    network_rx_bps += rx_bps
                    network_tx_bps += tx_bps
                    speed = _interface_speed_mbps(name)
                    if not speed:
                        continue
                    util = 100.0 * (rx_bps + tx_bps) * 8 / (speed * 1_000_000)
                    network_pct = max(network_pct or 0.0, min(100.0, util))
        if counters:
            self.last_network_sample = (now, counters)
        host = {}
        if cpu_pct is not None:
            host["cpu_pct"] = cpu_pct
        if memory_pct is not None:
            host["memory_pct"] = memory_pct
        if disk_pct is not None:
            host["disk_pct"] = disk_pct
        if network_pct is not None:
            host["network_pct"] = round(network_pct, 1)
        if counters and had_network_sample:
            host["network_rx_bps"] = round(network_rx_bps, 1)
            host["network_tx_bps"] = round(network_tx_bps, 1)
        return host

    def report_telemetry(self) -> None:
        host = self._host_telemetry()
        kubernetes = _collect_kubernetes()
        if not host and not kubernetes:
            return
        payload = {"node_id": self.node_id, "host": host, "kubernetes": kubernetes}
        self.post("/api/v1/agent-runtime/telemetry/", payload)

    def heartbeat(self, capabilities: list[str]) -> None:
        self.post(
            "/api/v1/agent-runtime/heartbeat/",
            {
                "node_id": self.node_id,
                "capabilities": capabilities,
                "agent_version": "local-agent-1.0",
            },
        )
        try:
            self.report_telemetry()
        except (OSError, ValueError) as exc:
            print(f"telemetry failed: {exc}", file=sys.stderr, flush=True)
        self.last_heartbeat = time.monotonic()

    def claim(self, capabilities: list[str]) -> dict | None:
        payload = self.post(
            "/api/v1/agent-runtime/commands/poll/",
            {"node_id": self.node_id, "capabilities": capabilities},
        )
        return payload.get("command")

    def report(self, command: dict, result: dict | None, error: dict | None) -> None:
        body = {
            "node_id": self.node_id,
            "outcome": "failed" if error else "succeeded",
        }
        if error:
            body["error"] = error
        else:
            body["result"] = result or {}
        self.post(
            f"/api/v1/agent-runtime/commands/{command['id']}/result/",
            body,
            lease=command.get("lease_token"),
        )

    def run_forever(self) -> None:
        capabilities = ["local.system_info", "local.disk_usage"]
        while True:
            if time.monotonic() - self.last_heartbeat > HEARTBEAT_SECONDS:
                try:
                    self.heartbeat(capabilities)
                except (urllib.error.URLError, OSError) as exc:
                    print(f"heartbeat failed: {exc}", file=sys.stderr, flush=True)
            try:
                command = self.claim(capabilities)
            except (urllib.error.URLError, OSError) as exc:
                print(f"poll failed: {exc}", file=sys.stderr, flush=True)
                time.sleep(POLL_SECONDS)
                continue
            if not command:
                time.sleep(POLL_SECONDS)
                continue
            print(f"running {command['command_type']}", flush=True)
            try:
                result = execute(command["command_type"], command.get("payload") or {})
                result_payload, error = result, None
            except Exception as exc:  # noqa: BLE001 - the runner reports any failure
                result_payload, error = None, {"code": "LOCAL_COMMAND_FAILED", "message": str(exc)}
            try:
                self.report(command, result_payload, error)
            except (urllib.error.URLError, OSError) as exc:
                print(f"result report failed: {exc}", file=sys.stderr, flush=True)


def main() -> int:
    parser = argparse.ArgumentParser(description="Local runner for the console")
    parser.add_argument("--base-url", default=os.environ.get("CONSOLE_BASE_URL", "http://127.0.0.1:8000"))
    parser.add_argument("--node-id", default=os.environ.get("LOCAL_RUNNER_NODE_ID", ""))
    parser.add_argument("--token-file", default=os.environ.get("LOCAL_RUNNER_TOKEN_FILE", ""))
    options = parser.parse_args()
    token = os.environ.get("LOCAL_RUNNER_TOKEN", "")
    if options.token_file:
        with open(options.token_file, encoding="utf-8") as handle:
            token = handle.read().strip()
    if not options.node_id or not token:
        parser.error("--node-id and a token (--token-file or LOCAL_RUNNER_TOKEN) are required")
    print(f"local runner {options.node_id} -> {options.base_url}", flush=True)
    Runner(options.base_url, options.node_id, token).run_forever()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
