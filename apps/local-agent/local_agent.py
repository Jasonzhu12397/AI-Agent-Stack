"""Local runner: executes read-only probes on the machine it is started on.

The console can target a conversation at *the local computer*. That target is
served by this process: it enrolls as an ``AgentNode`` of type ``local_runner``,
heartbeats, leases the commands the platform queues for it and answers with real
host facts. Nothing here is a stub — the numbers come from the machine that
runs it, and the platform records the command, the lease and the result with
the same code path it uses for EPH and Target agents.

Usage: enroll the runner with the Rust operator CLI and write its token once:

    cargo run --manifest-path apps/rust-api/Cargo.toml -- enroll-local-runner --token-file <path>

    python apps/local-agent/local_agent.py --base-url http://127.0.0.1:8000 \
        --node-id <uuid> --token-file .devdata/local-runner.token
"""

from __future__ import annotations

import argparse
import json
import os
import platform
import shutil
import socket
import subprocess
import sys
import threading
import time
import urllib.error
import urllib.request

HEARTBEAT_SECONDS = 15
POLL_SECONDS = 2
LEASE_RENEW_SECONDS = 30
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

    if command_type == "local.os_image.build":
        from packages.agent_contracts.os_image_build import execute_os_image_build

        role = str(payload.get("role") or "").strip()
        if role not in {"eph", "target"}:
            raise ValueError("os_image_build role must be eph or target")
        return execute_os_image_build(role, payload)
    if command_type == "local.pod_image.build":
        from packages.agent_contracts.pod_image_build import execute_pod_image_build

        return execute_pod_image_build(payload)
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


def _kubevirt_vm_cores(vm: dict) -> float:
    domain = (
        vm.get("spec", {}).get("template", {}).get("spec", {}).get("domain", {})
        if isinstance(vm.get("spec"), dict)
        else {}
    )
    cpu = domain.get("cpu") if isinstance(domain, dict) else {}
    if not isinstance(cpu, dict):
        cpu = {}
    sockets = cpu.get("sockets", 1)
    cores = cpu.get("cores", 1)
    threads = cpu.get("threads", 1)
    values = []
    for value in (sockets, cores, threads):
        if not isinstance(value, int) or isinstance(value, bool) or value < 1:
            values.append(1)
        else:
            values.append(value)
    return float(values[0] * values[1] * values[2])


def _kubevirt_vm_memory(vm: dict) -> float | None:
    domain = (
        vm.get("spec", {}).get("template", {}).get("spec", {}).get("domain", {})
        if isinstance(vm.get("spec"), dict)
        else {}
    )
    if not isinstance(domain, dict):
        return None
    resources = domain.get("resources", {})
    requests = resources.get("requests", {}) if isinstance(resources, dict) else {}
    memory = requests.get("memory") if isinstance(requests, dict) else None
    if not memory:
        guest = domain.get("memory", {})
        memory = guest.get("guest") if isinstance(guest, dict) else None
    return _parse_quantity(memory or "")


def _kubevirt_pod_usage() -> dict[tuple[str, str], dict[str, float]]:
    """Return virt-launcher pod usage keyed by (namespace, VMI name)."""
    documents = _run_json(
        ["kubectl", "top", "pods", "-A", "--selector", "kubevirt.io=virt-launcher", "-o", "json"],
        timeout=15,
    )
    if not documents:
        return {}
    usage: dict[tuple[str, str], dict[str, float]] = {}
    for item in documents.get("items") or []:
        metadata = item.get("metadata", {}) or {}
        namespace = metadata.get("namespace", "")
        labels = metadata.get("labels", {}) or {}
        name = labels.get("kubevirt.io/domain") or metadata.get("name", "")
        if not name.startswith("virt-launcher-"):
            domain = name
        else:
            domain = name[len("virt-launcher-"):]
            # Pod names are virt-launcher-<vmi>-<suffix>; VMI names may contain
            # dashes, so match against the VM inventory instead of guessing.
            domain = domain.rsplit("-", 1)[0]
        if not namespace or not domain:
            continue
        cpu = 0.0
        memory = 0.0
        for container in item.get("containers") or []:
            container_usage = container.get("usage", {}) or {}
            cpu += _parse_quantity(container_usage.get("cpu", "")) or 0.0
            memory += _parse_quantity(container_usage.get("memory", "")) or 0.0
        usage[(namespace, domain)] = {"cpu": cpu, "memory": memory}
    return usage


def _collect_kubevirt() -> list[dict]:
    """Read KubeVirt VM inventory and virt-launcher usage when metrics exist."""
    if shutil.which("kubectl") is None:
        return []
    documents = _run_json(
        ["kubectl", "get", "virtualmachines.kubevirt.io", "-A", "-o", "json"],
        timeout=15,
    )
    if not documents:
        return []
    pod_usage = _kubevirt_pod_usage()
    result: list[dict] = []
    for item in documents.get("items") or []:
        metadata = item.get("metadata", {}) or {}
        name = metadata.get("name", "")
        namespace = metadata.get("namespace", "")
        if not name or not namespace:
            continue
        printable = str((item.get("status", {}) or {}).get("printableStatus", "")).lower()
        running = printable in {"running", "migrating", "starting"}
        entry = {
            "name": f"{namespace}/{name}",
            "status": "running" if running else "stopped",
        }
        usage = pod_usage.get((namespace, name))
        cores = _kubevirt_vm_cores(item)
        memory = _kubevirt_vm_memory(item)
        if usage and running:
            if cores > 0:
                entry["cpu_pct"] = round(max(0.0, min(100.0, 100.0 * usage["cpu"] / cores)), 1)
            if memory and memory > 0:
                entry["memory_pct"] = round(
                    max(0.0, min(100.0, 100.0 * usage["memory"] / memory)), 1
                )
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
        self.last_lease_renew = 0.0
        self.active_command: dict | None = None
        self.active_command_lock = threading.Lock()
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
                    cpu_pct = round(
                        max(0.0, min(100.0, 100.0 * (delta_total - delta_idle) / delta_total)), 1
                    )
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
        virtual_machines = _collect_kubevirt()
        if not host and not kubernetes and not virtual_machines:
            return
        payload = {
            "node_id": self.node_id,
            "host": host,
            "kubernetes": kubernetes,
            "virtual_machines": virtual_machines,
        }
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

    def renew_lease(self, command: dict) -> None:
        self.post(
            f"/api/v1/agent-runtime/commands/{command['id']}/lease/renew/",
            {"node_id": self.node_id},
            lease=command.get("lease_token"),
        )

    def execute_and_report(self, command: dict) -> None:
        try:
            result_payload = execute(command["command_type"], command.get("payload") or {})
            error = None
        except Exception as exc:  # noqa: BLE001 - the runner reports any failure
            result_payload, error = None, {"code": "LOCAL_COMMAND_FAILED", "message": str(exc)}
        try:
            self.report(command, result_payload, error)
        except (urllib.error.URLError, OSError) as exc:
            print(f"result report failed: {exc}", file=sys.stderr, flush=True)
        finally:
            with self.active_command_lock:
                self.active_command = None

    def run_forever(self) -> None:
        capabilities = [
            "local.system_info",
            "local.disk_usage",
            "local.os_image.build",
            "local.pod_image.build",
        ]
        while True:
            if time.monotonic() - self.last_heartbeat > HEARTBEAT_SECONDS:
                try:
                    self.heartbeat(capabilities)
                except (urllib.error.URLError, OSError) as exc:
                    print(f"heartbeat failed: {exc}", file=sys.stderr, flush=True)
            with self.active_command_lock:
                active = self.active_command
            if active is not None:
                if time.monotonic() - self.last_lease_renew > LEASE_RENEW_SECONDS:
                    try:
                        self.renew_lease(active)
                        self.last_lease_renew = time.monotonic()
                    except (urllib.error.URLError, OSError) as exc:
                        print(f"lease renew failed: {exc}", file=sys.stderr, flush=True)
                time.sleep(1)
                continue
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
            self.last_lease_renew = time.monotonic()
            with self.active_command_lock:
                self.active_command = command
            threading.Thread(target=self.execute_and_report, args=(command,), daemon=True).start()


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
