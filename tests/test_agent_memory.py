from __future__ import annotations

import pytest
import yaml

from apps.target_agent import node_files
from packages import agent_memory


@pytest.fixture(autouse=True)
def memory_root(tmp_path, monkeypatch):
    monkeypatch.setenv(agent_memory.MEMORY_ENV, str(tmp_path / "memory"))
    monkeypatch.setenv(node_files.STATE_ENV, str(tmp_path / "state"))
    monkeypatch.setenv(node_files.ROOTS_ENV, str(tmp_path))
    return tmp_path


def _bundle(root, *, repair=True):
    bundle = root / "bundle"
    bundle.mkdir(parents=True)
    (bundle / "pre.sh").write_text(
        'if [ ! -f "$NODE_FILES_ROOT/fixed" ]; then echo "dependency missing" >&2; exit 3; fi\n',
        encoding="utf-8",
    )
    if repair:
        (bundle / "repair.sh").write_text('touch "$NODE_FILES_ROOT/fixed"\n', encoding="utf-8")
    (bundle / "manifest.yaml").write_text(
        yaml.safe_dump(
            {
                "stages": [
                    {
                        "phase": "preinit",
                        "script": "pre.sh",
                        "on_failure": [{"script": "repair.sh"}],
                    }
                ]
            }
        ),
        encoding="utf-8",
    )
    return bundle


def test_signature_ignores_timestamps_and_addresses():
    first = agent_memory.failure_signature(
        "NODE_FILES_STAGE_FAILED",
        "2026-12-04T10:11:12Z pid 4123 failed at 0xdeadbeef",
        3,
        "pre.sh",
    )
    second = agent_memory.failure_signature(
        "NODE_FILES_STAGE_FAILED",
        "2026-12-05T01:02:03Z pid 9911 failed at 0xcafebabe",
        3,
        "pre.sh",
    )
    assert first == second


def test_memory_records_and_recalls_experiences():
    agent_memory.remember_experience(
        "target",
        action="node_files.execute",
        outcome="failed",
        script="pre.sh",
        error_code="NODE_FILES_STAGE_FAILED",
        signature="sig1",
    )
    agent_memory.remember_experience(
        "target",
        action="node_files.execute",
        outcome="succeeded",
        script="pre.sh",
    )
    events = agent_memory.recall("target", script="pre.sh")
    assert [event["outcome"] for event in events] == ["succeeded", "failed"]
    summary = agent_memory.stats("target")
    assert summary["experiences"] == 2
    assert summary["failed"] == 1


def test_learned_fixes_are_ranked_by_real_successes():
    agent_memory.learn_fix("target", "sig1", "repair-a.sh", False)
    agent_memory.learn_fix("target", "sig1", "repair-b.sh", True)
    agent_memory.learn_fix("target", "sig1", "repair-b.sh", True)
    fixes = agent_memory.suggest_fixes("target", "sig1")
    assert fixes[0]["repair_script"] == "repair-b.sh"
    assert fixes[0]["trusted"] is True
    assert fixes[1]["repair_script"] == "repair-a.sh"


def test_agent_repairs_a_failed_stage_and_learns_the_fix(memory_root):
    bundle = _bundle(memory_root)
    first = node_files.execute(
        {"bundle_dir": str(bundle), "manifest": "manifest.yaml", "auto_repair": True}
    )
    assert first["status"] == "succeeded"
    stages = first["stages"]
    assert stages[0]["status"] == "failed"
    assert stages[1]["status"] == "succeeded"
    assert stages[1]["attempt"] == 2
    diagnosis = stages[0]["diagnosis"]
    assert diagnosis["recovered"] is True
    assert diagnosis["repair_attempts"][0]["script"] == "repair.sh"
    stats = agent_memory.stats("target")
    assert stats["learned_fixes"] >= 1
    assert (bundle / "fixed").exists()


def test_known_fix_is_suggested_but_not_run_without_auto_repair(memory_root):
    first_bundle = _bundle(memory_root)
    first = node_files.execute(
        {"bundle_dir": str(first_bundle), "manifest": "manifest.yaml", "auto_repair": True}
    )
    assert first["status"] == "succeeded"
    second_bundle = _bundle(memory_root / "second")
    assert not (second_bundle / "fixed").exists()
    second = node_files.execute(
        {"bundle_dir": str(second_bundle), "manifest": "manifest.yaml", "auto_repair": False}
    )
    assert second["status"] == "failed"
    suggestions = second["diagnosis"]["suggested_repairs"]
    assert suggestions and suggestions[0]["repair_script"] == "repair.sh"
    assert suggestions[0]["trusted"] is True


def test_diagnose_and_memory_commands_are_read_only(memory_root):
    from apps.target_agent.main import execute

    bundle = _bundle(memory_root)
    failed = node_files.execute(
        {"bundle_dir": str(bundle), "manifest": "manifest.yaml", "auto_repair": False}
    )
    signature = failed["signature"]
    assert signature
    diagnosis = execute(
        {
            "action": "target.node_files.diagnose",
            "payload": {
                "script": "pre.sh",
                "error_code": "NODE_FILES_STAGE_FAILED",
                "stderr": "dependency missing",
                "exit_code": 3,
            },
        }
    )
    assert diagnosis["signature"] == signature
    recalled = execute({"action": "target.memory.recall", "payload": {"script": "pre.sh"}})
    assert recalled["count"] >= 1
    summary = execute({"action": "target.memory.stats", "payload": {}})
    assert summary["memory"]["experiences"] >= 1
    assert summary["side_effects"] is False


def test_failed_repair_is_remembered_as_a_failure(memory_root):
    bundle = _bundle(memory_root, repair=False)
    (bundle / "repair.sh").write_text("exit 9\n", encoding="utf-8")
    result = node_files.execute(
        {"bundle_dir": str(bundle), "manifest": "manifest.yaml", "auto_repair": True}
    )
    assert result["status"] == "failed"
    assert result["diagnosis"]["recovered"] is False
    assert result["diagnosis"]["repair_attempts"][0]["status"] == "failed"
    fixes = agent_memory.suggest_fixes("target", result["signature"])
    assert not fixes or fixes[0]["failures"] >= 1


def test_forget_removes_one_experience(memory_root):
    from apps.target_agent.main import execute

    experience = agent_memory.remember_experience(
        "target", action="node_files.execute", outcome="succeeded"
    )
    result = execute(
        {"action": "target.memory.forget", "payload": {"experience_id": experience["id"]}}
    )
    assert result["deleted"] is True
    assert agent_memory.recall("target") == []


def test_eph_and_target_memories_do_not_mix():
    agent_memory.remember_experience(
        "target", action="node_files.execute", outcome="succeeded", script="only-target.sh"
    )
    assert agent_memory.recall("target", script="only-target.sh")
    assert agent_memory.recall("eph", script="only-target.sh") == []


def test_lessons_export_has_no_host_details_and_import_merges():
    agent_memory.learn_fix("target", "a" * 32, "repair.sh", True)
    lessons = agent_memory.export_lessons("target")
    assert lessons["version"] == 1
    assert lessons["contains_secrets"] is False
    assert lessons["fixes"][0]["repair_script"] == "repair.sh"
    assert "detail" not in lessons["fixes"][0]
    imported = agent_memory.import_lessons("eph", lessons)
    assert imported["imported"] == 1
    assert imported["side_effects"] is True
    repeated = agent_memory.import_lessons("eph", lessons)
    assert repeated["unchanged"] == 1
    assert repeated["side_effects"] is False
    assert agent_memory.suggest_fixes("eph", "a" * 32)[0]["repair_script"] == "repair.sh"


def test_lessons_import_rejects_traversal_and_bad_shapes():
    lessons = {
        "version": 1,
        "fixes": [
            {"signature": "a" * 32, "repair_script": "../escape.sh", "successes": 1, "failures": 0},
            {"signature": "not-hex", "repair_script": "ok.sh", "successes": 1, "failures": 0},
            {"signature": "b" * 32, "repair_script": "ok.sh", "successes": -1, "failures": 0},
        ],
    }
    result = agent_memory.import_lessons("eph", lessons)
    assert result["imported"] == 0
    assert result["skipped"] == 3
    assert result["side_effects"] is False


def test_memory_export_and_import_commands_are_dispatched():
    from apps.eph_agent.main import execute
    from apps.target_agent.main import execute as target_execute

    agent_memory.learn_fix("target", "c" * 32, "repair.sh", True)
    exported = target_execute({"action": "target.memory.export", "payload": {}})
    assert exported["lessons"]["count"] == 1
    assert exported["side_effects"] is False
    imported = execute(
        {"action": "eph.memory.import", "payload": {"lessons": exported["lessons"]}}
    )
    assert imported["imported"] == 1
    assert imported["side_effects"] is True


def test_memory_prune_command_is_dispatched_for_both_agents():
    from apps.eph_agent.main import execute
    from apps.target_agent.main import execute as target_execute

    for index in range(3):
        agent_memory.remember_experience(
            "target",
            action="node_files.execute",
            outcome="failed",
            script=f"pre-{index}.sh",
            signature="sig-prune",
        )
    pruned = target_execute(
        {"action": "target.memory.prune", "payload": {"keep_experiences": 1}}
    )
    assert pruned["status"] == "succeeded"
    assert pruned["deleted"] == 2
    stats = execute({"action": "eph.memory.stats", "payload": {}})
    assert stats["status"] == "succeeded"
    pruned_eph = execute(
        {"action": "eph.memory.prune", "payload": {"keep_experiences": 10}}
    )
    assert pruned_eph["status"] == "succeeded"


def test_rank_repairs_quarantines_never_succeeding_scripts():
    signature = agent_memory.failure_signature(
        "NODE_FILES_STAGE_FAILED", "dependency missing", 3, "pre.sh"
    )
    for _ in range(3):
        agent_memory.learn_fix("target", signature, "dead.sh", False)
    agent_memory.learn_fix("target", signature, "good.sh", True)
    ranked = agent_memory.rank_repairs(
        "target", signature, ["dead.sh", "good.sh", "fresh.sh"]
    )
    assert ranked["quarantined"] == ["dead.sh"]
    assert ranked["ordered"] == ["good.sh", "fresh.sh"]


def test_repairs_skip_a_quarantined_script(memory_root):
    bundle = _bundle(memory_root)
    marker = memory_root / "dead-ran"
    (bundle / "dead.sh").write_text(
        f"touch {marker}\n", encoding="utf-8"
    )
    signature = agent_memory.failure_signature(
        "NODE_FILES_STAGE_FAILED", "dependency missing", 3, "pre.sh"
    )
    for _ in range(3):
        agent_memory.learn_fix("target", signature, "dead.sh", False)
    import yaml as _yaml

    (bundle / "manifest.yaml").write_text(
        _yaml.safe_dump(
            {
                "stages": [
                    {
                        "phase": "preinit",
                        "script": "pre.sh",
                        "on_failure": [{"script": "dead.sh"}, {"script": "repair.sh"}],
                    }
                ]
            }
        ),
        encoding="utf-8",
    )
    result = node_files.execute(
        {
            "bundle_dir": str(bundle),
            "manifest": "manifest.yaml",
            "auto_repair": True,
        }
    )
    assert result["status"] == "succeeded"
    assert not marker.exists()
    at_least_one = any(
        stage["phase"] == "preinit" for stage in result["stages"]
    )
    assert at_least_one


def test_prune_keeps_successes_and_bounds_history():
    for index in range(5):
        agent_memory.remember_experience(
            "target",
            action="node_files.execute",
            phase="preinit",
            script="pre.sh",
            sha256="a" * 64,
            outcome="failed",
            exit_code=3,
            error_code="NODE_FILES_STAGE_FAILED",
            signature="sig-old",
            detail=f"failure {index}",
        )
    agent_memory.remember_experience(
        "target",
        action="node_files.execute",
        phase="preinit",
        script="pre.sh",
        sha256="a" * 64,
        outcome="succeeded",
        exit_code=0,
        signature="sig-win",
        detail="fixed",
    )
    for index in range(4):
        agent_memory.learn_fix("target", f"sig-{index}", f"repair-{index}.sh", index % 2 == 0)
    result = agent_memory.prune_memory("target", keep_experiences=2, keep_fixes=2)
    assert result["deleted_experiences"] == 4
    assert result["kept_experiences"] == 2
    remaining = agent_memory.recall("target", limit=10)
    assert len(remaining) == 2
    assert any(item["outcome"] == "succeeded" for item in remaining)
    assert result["deleted_fixes"] == 2
    assert agent_memory.export_lessons("target")["count"] == 2
    with pytest.raises(agent_memory.AgentMemoryError):
        agent_memory.prune_memory("target", keep_experiences=0)


def test_prune_rejects_out_of_range_fix_limit():
    with pytest.raises(agent_memory.AgentMemoryError):
        agent_memory.prune_memory("target", keep_fixes=5000)


def test_noisy_script_output_is_capped_without_blocking(memory_root):
    bundle = memory_root / "noisy"
    bundle.mkdir()
    (bundle / "noisy.sh").write_text(
        "head -c 2000000 /dev/zero | tr '\\0' x\n", encoding="utf-8"
    )
    (bundle / "manifest.yaml").write_text(
        yaml.safe_dump(
            {"stages": [{"phase": "preinit", "script": "noisy.sh", "timeout_seconds": 30}]}
        ),
        encoding="utf-8",
    )
    result = node_files.execute(
        {"bundle_dir": str(bundle), "manifest": "manifest.yaml"}
    )
    assert result["status"] == "succeeded"
    stage = result["stages"][0]
    assert stage["stdout_truncated"] is True
    from packages import node_files_runner

    assert len(stage["stdout"]) <= node_files_runner.MAX_OUTPUT + len("\n...[truncated]")
    assert stage["stdout"].endswith("...[truncated]")
