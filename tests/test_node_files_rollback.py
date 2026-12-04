from __future__ import annotations

import pytest
import yaml

from apps.target_agent import node_files
from packages import node_files_runner


@pytest.fixture(autouse=True)
def bundle_root(tmp_path, monkeypatch):
    monkeypatch.setenv(node_files.ROOTS_ENV, str(tmp_path))
    monkeypatch.setenv(node_files.STATE_ENV, str(tmp_path / "state"))
    monkeypatch.setenv("AGENT_MEMORY_DIR", str(tmp_path / "memory"))
    bundle = tmp_path / "bundle"
    bundle.mkdir()
    (bundle / "first.sh").write_text(
        'touch "$NODE_FILES_ROOT/configured"\n', encoding="utf-8"
    )
    (bundle / "undo_first.sh").write_text(
        'rm -f "$NODE_FILES_ROOT/configured"\n', encoding="utf-8"
    )
    (bundle / "second.sh").write_text("echo broken >&2\nexit 4\n", encoding="utf-8")
    (bundle / "manifest.yaml").write_text(
        yaml.safe_dump(
            {
                "stages": [
                    {
                        "phase": "preinit",
                        "script": "first.sh",
                        "rollback": {"script": "undo_first.sh"},
                    },
                    {"phase": "prekubeadm", "script": "second.sh"},
                ]
            }
        ),
        encoding="utf-8",
    )
    return bundle


def test_rollback_is_opt_in(bundle_root):
    result = node_files.execute(
        {"bundle_dir": str(bundle_root), "manifest": "manifest.yaml"}
    )
    assert result["status"] == "failed"
    assert "rollbacks" not in result
    assert (bundle_root / "configured").exists()


def test_rollback_runs_explicit_inverse_and_clears_state(bundle_root):
    result = node_files.execute(
        {
            "bundle_dir": str(bundle_root),
            "manifest": "manifest.yaml",
            "rollback_on_failure": True,
        }
    )
    assert result["status"] == "rolled_back"
    assert result["rolled_back"] is True
    assert result["rollbacks"][0]["rollback_script"] == "undo_first.sh"
    assert result["rollbacks"][0]["status"] == "succeeded"
    assert not (bundle_root / "configured").exists()
    state = node_files_runner._load_state()
    assert not any("first.sh" in key for key in state)


def test_rollback_failure_is_not_reported_as_recovered(bundle_root):
    (bundle_root / "undo_first.sh").write_text("exit 7\n", encoding="utf-8")
    result = node_files.execute(
        {
            "bundle_dir": str(bundle_root),
            "manifest": "manifest.yaml",
            "rollback_on_failure": True,
        }
    )
    assert result["status"] == "failed"
    assert result["error_code"] == "NODE_FILES_ROLLBACK_FAILED"
    assert result["rolled_back"] is False
    assert result["rollbacks"][0]["status"] == "failed"


def test_dry_run_lists_rollback_script(bundle_root):
    result = node_files.execute(
        {"bundle_dir": str(bundle_root), "manifest": "manifest.yaml", "dry_run": True}
    )
    assert result["status"] == "planned"
    assert result["stages"][0]["rollback_script"] == "undo_first.sh"
    assert result["stages"][1]["rollback_script"] is None
