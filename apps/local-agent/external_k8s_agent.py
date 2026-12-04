"""Read-only Kubernetes telemetry agent for external clusters.

The agent runs inside the cluster network and uses the operator-provided
KUBECONFIG. It reports node readiness and, when metrics-server is available,
CPU and memory usage. It never accepts write commands.
"""

from __future__ import annotations

import argparse
import os
import sys
import time

from local_agent import (
    HEARTBEAT_SECONDS,
    Runner,
    _collect_kubernetes,
    _collect_kubevirt,
)


class ExternalKubernetesRunner(Runner):
    def report_telemetry(self) -> None:
        kubernetes = _collect_kubernetes()
        virtual_machines = _collect_kubevirt()
        if not kubernetes and not virtual_machines:
            print(
                "kubectl returned no nodes or VMs; nothing to report",
                file=sys.stderr,
                flush=True,
            )
            return
        self.post(
            "/api/v1/agent-runtime/telemetry/",
            {
                "node_id": self.node_id,
                "kubernetes": kubernetes,
                "virtual_machines": virtual_machines,
            },
        )

    def run_forever(self) -> None:
        capabilities = ["cluster.observe", "k8s.telemetry"]
        while True:
            try:
                self.heartbeat(capabilities)
            except (OSError, ValueError) as exc:
                print(f"heartbeat failed: {exc}", file=sys.stderr, flush=True)
            try:
                self.report_telemetry()
            except (OSError, ValueError) as exc:
                print(f"telemetry failed: {exc}", file=sys.stderr, flush=True)
            time.sleep(HEARTBEAT_SECONDS)


def main() -> int:
    parser = argparse.ArgumentParser(description="Read-only external Kubernetes telemetry agent")
    parser.add_argument("--base-url", default=os.environ.get("CONSOLE_BASE_URL", "http://127.0.0.1:8000"))
    parser.add_argument("--node-id", default=os.environ.get("EXTERNAL_CLUSTER_NODE_ID", ""))
    parser.add_argument("--token", default=os.environ.get("EXTERNAL_CLUSTER_TOKEN", ""))
    parser.add_argument("--token-file", default=os.environ.get("EXTERNAL_CLUSTER_TOKEN_FILE", ""))
    options = parser.parse_args()
    token = options.token
    if options.token_file:
        with open(options.token_file, encoding="utf-8") as handle:
            token = handle.read().strip()
    if not options.node_id or not token:
        parser.error("--node-id and a token (--token or --token-file) are required")
    print(f"external k8s agent {options.node_id} -> {options.base_url}", flush=True)
    ExternalKubernetesRunner(options.base_url, options.node_id, token).run_forever()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
