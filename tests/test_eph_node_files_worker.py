from __future__ import annotations

from apps.eph_agent import runtime_worker
from packages import agent_memory, node_files_runner


def _bundle(tmp_path, monkeypatch):
    bundle = tmp_path / "bundle"
    bundle.mkdir()
    (bundle / "manifest.yaml").write_text("stages: []\n", encoding="utf-8")
    (bundle / "preinit.sh").write_text("#!/bin/sh\necho ok\n", encoding="utf-8")
    monkeypatch.setenv(node_files_runner.STATE_ENV, str(tmp_path / "state"))
    monkeypatch.setenv(node_files_runner.ROOTS_ENV, str(tmp_path))
    monkeypatch.setenv(agent_memory.MEMORY_ENV, str(tmp_path / "memory"))
    return bundle


def test_inspects_a_bundle_without_executing_it(tmp_path, monkeypatch):
    bundle = _bundle(tmp_path, monkeypatch)
    result = runtime_worker.execute("eph.node_files.inspect", {"bundle_dir": str(bundle)})
    assert result["status"] == "succeeded"
    assert result["side_effects"] is False
    assert result["scripts"][0]["script"] == "preinit.sh"


def test_reports_an_unknown_action_instead_of_executing_it(tmp_path, monkeypatch):
    _bundle(tmp_path, monkeypatch)
    result = runtime_worker.execute("eph.ironic.provision", {"host": "x"})
    assert result["status"] == "failed"
    assert result["error_code"] == "COMMAND_NOT_SUPPORTED_BY_NODE_FILES_WORKER"
    assert result["side_effects"] is False
