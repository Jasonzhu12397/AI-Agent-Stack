"""KubeVirt VM telemetry collection contract."""

from __future__ import annotations

import importlib.util
import os
from pathlib import Path

import pytest


def _load_local_agent():
    path = Path(__file__).resolve().parents[1] / "apps" / "local-agent" / "local_agent.py"
    spec = importlib.util.spec_from_file_location("local_agent_under_test", path)
    module = importlib.util.module_from_spec(spec)
    assert spec.loader is not None
    spec.loader.exec_module(module)
    return module


def test_collect_kubevirt_reports_running_and_stopped(monkeypatch, tmp_path) -> None:
    kubectl = tmp_path / "kubectl"
    kubectl.write_text(
        """#!/usr/bin/env bash
if [ "$1" = "get" ]; then
cat <<'JSON'
{"items":[
 {"metadata":{"name":"demo","namespace":"vms"},
  "spec":{"template":{"spec":{"domain":{"cpu":{"cores":2,"sockets":1,"threads":1},
   "resources":{"requests":{"memory":"2Gi"}}}}}},
  "status":{"printableStatus":"Running"}},
 {"metadata":{"name":"halted","namespace":"vms"},
  "spec":{"template":{"spec":{"domain":{"cpu":{"cores":1},
   "resources":{"requests":{"memory":"1Gi"}}}}}},
  "status":{"printableStatus":"Stopped"}}
]}
JSON
elif [ "$1" = "top" ]; then
cat <<'JSON'
{"items":[{"metadata":{"name":"virt-launcher-demo-abc","namespace":"vms",
 "labels":{"kubevirt.io/domain":"demo"}},
 "containers":[{"usage":{"cpu":"100m","memory":"1Gi"}}]}]}
JSON
fi
""",
        encoding="utf-8",
    )
    kubectl.chmod(0o755)
    monkeypatch.setenv("PATH", f"{tmp_path}:{os.environ.get('PATH', '')}")
    module = _load_local_agent()
    result = module._collect_kubevirt()
    assert result == [
        {"name": "vms/demo", "status": "running", "cpu_pct": 5.0, "memory_pct": 50.0},
        {"name": "vms/halted", "status": "stopped"},
    ]
