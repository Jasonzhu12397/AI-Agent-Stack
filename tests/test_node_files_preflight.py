from __future__ import annotations

import pytest
import yaml

from apps.eph_agent.main import execute as eph_execute
from apps.target_agent import node_files


@pytest.fixture(autouse=True)
def bundle(tmp_path, monkeypatch):
    monkeypatch.setenv(node_files.ROOTS_ENV, str(tmp_path))
    monkeypatch.setenv(node_files.STATE_ENV, str(tmp_path / "state"))
    monkeypatch.setenv("AGENT_MEMORY_DIR", str(tmp_path / "memory"))
    bundle = tmp_path / "bundle"
    bundle.mkdir()
    (bundle / "stage.sh").write_text(
        'touch "$NODE_FILES_ROOT/stage-ran"\n', encoding="utf-8"
    )
    return bundle


def _write_manifest(bundle, preflight):
    (bundle / "manifest.yaml").write_text(
        yaml.safe_dump(
            {
                "preflight": preflight,
                "stages": [{"phase": "preinit", "script": "stage.sh"}],
            }
        ),
        encoding="utf-8",
    )
    return bundle


def test_preflight_gate_passes_declared_requirements(bundle):
    _write_manifest(
        bundle,
        {
            "commands": ["bash"],
            "paths": [str(bundle)],
            "min_free_disk_gb": 0,
        },
    )
    result = node_files.execute({"bundle_dir": str(bundle), "manifest": "manifest.yaml"})
    assert result["status"] == "succeeded"
    assert result["preflight"]["ok"] is True
    assert (bundle / "stage-ran").exists()


def test_preflight_gate_blocks_before_any_stage_when_binary_missing(bundle):
    _write_manifest(
        bundle,
        {"commands": ["definitely-not-installed-agent-command"], "paths": [str(bundle)]},
    )
    result = node_files.execute({"bundle_dir": str(bundle), "manifest": "manifest.yaml"})
    assert result["status"] == "blocked"
    assert result["error_code"] == "NODE_FILES_PREFLIGHT_FAILED"
    assert result["preflight"]["missing"][0]["kind"] == "command"
    assert not (bundle / "stage-ran").exists()


def test_preflight_action_is_read_only(bundle):
    _write_manifest(
        bundle,
        {"paths": ["/definitely/missing/path"], "kernel_modules": ["no_such_module"]},
    )
    result = node_files.preflight({"bundle_dir": str(bundle), "manifest": "manifest.yaml"})
    assert result["ok"] is False
    assert result["declared"] is True
    assert len(result["missing"]) >= 2
    assert result["side_effects"] is False
    assert not (bundle / "stage-ran").exists()


def test_preflight_rejects_command_injection_names(bundle):
    _write_manifest(bundle, {"commands": ["bash -c id"]})
    with pytest.raises(node_files.NodeFilesError) as raised:
        node_files.preflight({"bundle_dir": str(bundle), "manifest": "manifest.yaml"})
    assert raised.value.code == "NODE_FILES_PREFLIGHT_INVALID"


def test_dry_run_reports_preflight_without_execution(bundle):
    _write_manifest(bundle, {"commands": ["bash"], "min_free_disk_gb": 0})
    result = node_files.execute(
        {"bundle_dir": str(bundle), "manifest": "manifest.yaml", "dry_run": True}
    )
    assert result["status"] == "planned"
    assert result["preflight_ok"] is True
    assert not (bundle / "stage-ran").exists()


def test_eph_dispatches_preflight_action(bundle):
    _write_manifest(bundle, {"commands": ["bash"]})
    result = eph_execute(
        {
            "action": "eph.node_files.preflight",
            "payload": {"bundle_dir": str(bundle), "manifest": "manifest.yaml"},
        }
    )
    assert result["ok"] is True
    assert result["side_effects"] is False


def test_syntax_error_blocks_execution_before_any_side_effect(bundle):
    (bundle / "stage.sh").write_text(
        'if [ -f "$NODE_FILES_ROOT/x" ]; then\n', encoding="utf-8"
    )
    _write_manifest(bundle, None)
    planned = node_files.execute(
        {"bundle_dir": str(bundle), "manifest": "manifest.yaml", "dry_run": True}
    )
    assert planned["syntax"]["ok"] is False
    result = node_files.execute({"bundle_dir": str(bundle), "manifest": "manifest.yaml"})
    assert result["status"] == "failed"
    assert result["error_code"] == "NODE_FILES_SYNTAX_INVALID"
    assert result["side_effects"] is False
    assert not (bundle / "stage-ran").exists()
