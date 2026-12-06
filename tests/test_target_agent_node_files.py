from __future__ import annotations

from pathlib import Path

import pytest

from apps.target_agent import node_files


@pytest.fixture(autouse=True)
def _isolated_agent_state(tmp_path, monkeypatch):
    monkeypatch.setenv(node_files.STATE_ENV, str(tmp_path / "state"))


def _bundle(tmp_path: Path) -> Path:
    bundle = tmp_path / "bundle"
    bundle.mkdir()
    (bundle / "preinit.sh").write_text('echo pre >> "$NODE_FILES_ROOT/order"\n', encoding="utf-8")
    (bundle / "post.sh").write_text('echo post >> "$NODE_FILES_ROOT/order"\n', encoding="utf-8")
    return bundle


def _payload(bundle: Path, **overrides):
    value = {
        "bundle_dir": str(bundle),
        "stages": [
            {"phase": "preinit", "script": "preinit.sh", "timeout_seconds": 30},
            {"phase": "finalize", "script": "post.sh", "timeout_seconds": 30},
        ],
    }
    value.update(overrides)
    return value


def test_runs_stages_in_order_and_skips_a_completed_digest(tmp_path, monkeypatch):
    bundle = _bundle(tmp_path)
    monkeypatch.setenv(node_files.ROOTS_ENV, str(tmp_path))
    monkeypatch.setenv(node_files.STATE_ENV, str(tmp_path / "state"))
    first = node_files.execute(_payload(bundle))
    assert first["status"] == "succeeded", first
    assert (bundle / "order").read_text().split() == ["pre", "post"]
    second = node_files.execute(_payload(bundle))
    assert second["status"] == "succeeded"
    assert [item["status"] for item in second["stages"]] == ["skipped", "skipped"]
    assert (bundle / "order").read_text().split() == ["pre", "post"]


def test_a_failed_stage_stops_the_bundle(tmp_path, monkeypatch):
    bundle = _bundle(tmp_path)
    (bundle / "preinit.sh").write_text("exit 7\n", encoding="utf-8")
    monkeypatch.setenv(node_files.ROOTS_ENV, str(tmp_path))
    monkeypatch.setenv(node_files.STATE_ENV, str(tmp_path / "state"))
    result = node_files.execute(_payload(bundle))
    assert result["status"] == "failed"
    assert result["failed_stage"] == "preinit.sh"
    assert result["stages"][0]["exit_code"] == 7
    assert not (bundle / "order").exists()


def test_rejects_scripts_outside_the_bundle(tmp_path, monkeypatch):
    bundle = _bundle(tmp_path)
    monkeypatch.setenv(node_files.ROOTS_ENV, str(tmp_path))
    outside = tmp_path / "outside.sh"
    outside.write_text("exit 0\n", encoding="utf-8")
    with pytest.raises(node_files.NodeFilesError) as raised:
        node_files.execute(
            {"bundle_dir": str(bundle), "stages": [{"phase": "preinit", "script": "../outside.sh"}]}
        )
    assert raised.value.code == "NODE_FILES_SCRIPT_PATH_INVALID"


def test_rejects_a_bundle_outside_the_allowlist(tmp_path, monkeypatch):
    bundle = _bundle(tmp_path)
    monkeypatch.setenv(node_files.ROOTS_ENV, "/node_files")
    with pytest.raises(node_files.NodeFilesError) as raised:
        node_files.execute(_payload(bundle))
    assert raised.value.code == "NODE_FILES_BUNDLE_OUTSIDE_ALLOWED_ROOT"


def test_timeout_kills_the_stage_process_group(tmp_path, monkeypatch):
    bundle = _bundle(tmp_path)
    (bundle / "preinit.sh").write_text("sleep 5\n", encoding="utf-8")
    monkeypatch.setenv(node_files.ROOTS_ENV, str(tmp_path))
    monkeypatch.setenv(node_files.STATE_ENV, str(tmp_path / "state"))
    result = node_files.execute(
        {
            "bundle_dir": str(bundle),
            "stages": [{"phase": "preinit", "script": "preinit.sh", "timeout_seconds": 1}],
        }
    )
    assert result["status"] == "failed"
    assert result["error_code"] == "NODE_FILES_TIMEOUT"
    assert result["stages"][0]["duration_seconds"] >= 1


def test_target_agent_dispatches_the_node_files_action(tmp_path, monkeypatch):
    from apps.target_agent.main import execute

    bundle = _bundle(tmp_path)
    monkeypatch.setenv(node_files.ROOTS_ENV, str(tmp_path))
    monkeypatch.setenv(node_files.STATE_ENV, str(tmp_path / "state"))
    result = execute({"action": "target.node_files.execute", "payload": _payload(bundle)})
    assert result["status"] == "succeeded", result
    assert result["side_effects"] is True
    assert (bundle / "order").read_text().split() == ["pre", "post"]


def test_target_agent_blocks_a_path_escape_during_dispatch(tmp_path, monkeypatch):
    from apps.target_agent.main import execute

    bundle = _bundle(tmp_path)
    monkeypatch.setenv(node_files.ROOTS_ENV, str(tmp_path))
    result = execute(
        {
            "action": "target.node_files.execute",
            "payload": {
                "bundle_dir": str(bundle),
                "stages": [{"phase": "preinit", "script": "../escape.sh"}],
            },
        }
    )
    assert result["status"] == "blocked"
    assert result["error_code"] == "NODE_FILES_SCRIPT_PATH_INVALID"
    assert result["side_effects"] is False


def test_eph_agent_dispatches_the_same_bundle_runner(tmp_path, monkeypatch):
    from apps.eph_agent.main import execute

    bundle = _bundle(tmp_path)
    monkeypatch.setenv(node_files.ROOTS_ENV, str(tmp_path))
    monkeypatch.setenv(node_files.STATE_ENV, str(tmp_path / "state"))
    result = execute({"action": "eph.node_files.execute", "payload": _payload(bundle)})
    assert result["status"] == "succeeded", result
    assert (bundle / "order").read_text().split() == ["pre", "post"]


def test_eph_agent_blocks_a_path_escape(tmp_path, monkeypatch):
    from apps.eph_agent.main import execute

    bundle = _bundle(tmp_path)
    monkeypatch.setenv(node_files.ROOTS_ENV, str(tmp_path))
    result = execute(
        {
            "action": "eph.node_files.execute",
            "payload": {
                "bundle_dir": str(bundle),
                "stages": [{"phase": "preinit", "script": "/etc/passwd.sh"}],
            },
        }
    )
    assert result["status"] == "blocked"
    assert result["error_code"] == "NODE_FILES_SCRIPT_PATH_INVALID"


def test_runs_the_bundle_manifest_without_an_inline_stage_list(tmp_path, monkeypatch):
    bundle = _bundle(tmp_path)
    (bundle / "manifest.yaml").write_text(
        "stages:\n"
        "  - phase: preinit\n"
        "    script: preinit.sh\n"
        "  - phase: finalize\n"
        "    script: post.sh\n",
        encoding="utf-8",
    )
    monkeypatch.setenv(node_files.ROOTS_ENV, str(tmp_path))
    monkeypatch.setenv(node_files.STATE_ENV, str(tmp_path / "state"))
    result = node_files.execute({"bundle_dir": str(bundle), "manifest": "manifest.yaml"})
    assert result["status"] == "succeeded", result
    assert result["manifest"] == "manifest.yaml"
    assert (bundle / "order").read_text().split() == ["pre", "post"]


def test_dry_run_validates_without_running(tmp_path, monkeypatch):
    bundle = _bundle(tmp_path)
    monkeypatch.setenv(node_files.ROOTS_ENV, str(tmp_path))
    result = node_files.execute({**_payload(bundle), "dry_run": True})
    assert result["status"] == "planned"
    assert result["side_effects"] is False
    assert not (bundle / "order").exists()
    assert [stage["script"] for stage in result["stages"]] == ["preinit.sh", "post.sh"]


def test_rejects_a_phase_that_moves_backwards(tmp_path, monkeypatch):
    bundle = _bundle(tmp_path)
    monkeypatch.setenv(node_files.ROOTS_ENV, str(tmp_path))
    with pytest.raises(node_files.NodeFilesError) as raised:
        node_files.execute(
            {
                "bundle_dir": str(bundle),
                "stages": [
                    {"phase": "postkubeadm", "script": "post.sh"},
                    {"phase": "preinit", "script": "preinit.sh"},
                ],
            }
        )
    assert raised.value.code == "NODE_FILES_PHASE_ORDER_INVALID"


def test_manifest_scripts_receive_only_explicit_environment(tmp_path, monkeypatch):
    bundle = _bundle(tmp_path)
    (bundle / "preinit.sh").write_text(
        'echo "$NODE_NAME" > "$NODE_FILES_ROOT/name"\n', encoding="utf-8"
    )
    monkeypatch.setenv(node_files.ROOTS_ENV, str(tmp_path))
    monkeypatch.setenv(node_files.STATE_ENV, str(tmp_path / "state"))
    monkeypatch.setenv("LEAKED_SECRET", "do-not-inherit")
    result = node_files.execute(
        {
            **_payload(bundle),
            "env": {"NODE_NAME": "cp-01"},
            "stages": [{"phase": "preinit", "script": "preinit.sh"}],
        }
    )
    assert result["status"] == "succeeded", result
    assert (bundle / "name").read_text().strip() == "cp-01"


def test_inspect_lists_scripts_without_executing(tmp_path, monkeypatch):
    bundle = _bundle(tmp_path)
    (bundle / "id_rsa").write_text("secret", encoding="utf-8")
    monkeypatch.setenv(node_files.ROOTS_ENV, str(tmp_path))
    monkeypatch.setenv(node_files.STATE_ENV, str(tmp_path / "state"))
    result = node_files.inspect_bundle({"bundle_dir": str(bundle)})
    assert result["status"] == "succeeded"
    assert result["error_code"] is None
    assert result["script_count"] == 2
    assert {item["script"] for item in result["scripts"]} == {"preinit.sh", "post.sh"}
    assert result["side_effects"] is False
    assert not (bundle / "order").exists()


def test_inspect_flags_sensitive_script_names(tmp_path, monkeypatch):
    bundle = tmp_path / "bundle"
    bundle.mkdir()
    (bundle / "id_rsa.sh").write_text("exit 0\n", encoding="utf-8")
    monkeypatch.setenv(node_files.ROOTS_ENV, str(tmp_path))
    result = node_files.inspect_bundle({"bundle_dir": str(bundle)})
    assert result["scripts"][0]["sensitive_name"] is True


def test_eph_agent_exposes_the_read_only_inspector(tmp_path, monkeypatch):
    from apps.eph_agent.main import execute

    bundle = _bundle(tmp_path)
    monkeypatch.setenv(node_files.ROOTS_ENV, str(tmp_path))
    result = execute({"action": "eph.node_files.inspect", "payload": {"bundle_dir": str(bundle)}})
    assert result["script_count"] == 2
    assert result["side_effects"] is False


def _discoverable_bundle(tmp_path: Path) -> Path:
    bundle = tmp_path / "discover"
    (bundle / "init-only-scripts").mkdir(parents=True)
    (bundle / "postkubeadm").mkdir()
    (bundle / "repair").mkdir()
    (bundle / "preinit.sh").write_text('echo pre >> "$NODE_FILES_ROOT/order"\n', encoding="utf-8")
    (bundle / "init-only-scripts" / "prepare_cloud_init.sh").write_text(
        'echo cloud >> "$NODE_FILES_ROOT/order"\n', encoding="utf-8"
    )
    (bundle / "postkubeadm" / "configure_network.sh").write_text(
        'echo net >> "$NODE_FILES_ROOT/order"\n', encoding="utf-8"
    )
    (bundle / "finalize_postkubeadm.sh").write_text(
        'echo done >> "$NODE_FILES_ROOT/order"\n', encoding="utf-8"
    )
    (bundle / "repair" / "postkubeadm_repair.sh").write_text("exit 1\n", encoding="utf-8")
    (bundle / "id_rsa.sh").write_text("exit 1\n", encoding="utf-8")
    (bundle / "unknown_tool.sh").write_text("exit 1\n", encoding="utf-8")
    return bundle


def test_discovery_proposes_only_recognizable_scripts_in_phase_order(tmp_path):
    bundle = _discoverable_bundle(tmp_path)
    proposal = node_files.discover_stages(bundle)
    assert [stage["phase"] for stage in proposal["stages"]] == [
        "preinit",
        "preinit",
        "postkubeadm",
        "finalize",
    ]
    assert [stage["script"] for stage in proposal["stages"]] == [
        "preinit.sh",
        "init-only-scripts/prepare_cloud_init.sh",
        "postkubeadm/configure_network.sh",
        "finalize_postkubeadm.sh",
    ]
    skipped = {item["script"] for item in proposal["skipped"]}
    assert skipped == {"repair/postkubeadm_repair.sh", "id_rsa.sh", "unknown_tool.sh"}


def test_auto_discovery_requires_an_explicit_flag(tmp_path, monkeypatch):
    bundle = _discoverable_bundle(tmp_path)
    monkeypatch.setenv(node_files.ROOTS_ENV, str(tmp_path))
    with pytest.raises(node_files.NodeFilesError) as raised:
        node_files.execute({"bundle_dir": str(bundle), "dry_run": True})
    assert raised.value.code == "NODE_FILES_STAGES_REQUIRED"


def test_auto_discovery_dry_run_plans_without_executing(tmp_path, monkeypatch):
    bundle = _discoverable_bundle(tmp_path)
    monkeypatch.setenv(node_files.ROOTS_ENV, str(tmp_path))
    result = node_files.execute({"bundle_dir": str(bundle), "dry_run": True, "auto_discover": True})
    assert result["status"] == "planned"
    assert result["auto_discovered"] is True
    assert [stage["script"] for stage in result["stages"]] == [
        "preinit.sh",
        "init-only-scripts/prepare_cloud_init.sh",
        "postkubeadm/configure_network.sh",
        "finalize_postkubeadm.sh",
    ]
    assert result["side_effects"] is False
    assert not (bundle / "order").exists()


def test_auto_discovery_executes_explicitly_and_keeps_idempotency(tmp_path, monkeypatch):
    bundle = _discoverable_bundle(tmp_path)
    monkeypatch.setenv(node_files.ROOTS_ENV, str(tmp_path))
    monkeypatch.setenv(node_files.STATE_ENV, str(tmp_path / "state"))
    first = node_files.execute({"bundle_dir": str(bundle), "auto_discover": True})
    assert first["status"] == "succeeded", first
    assert (bundle / "order").read_text().split() == ["pre", "cloud", "net", "done"]
    second = node_files.execute({"bundle_dir": str(bundle), "auto_discover": True})
    assert [item["status"] for item in second["stages"]] == ["skipped"] * 4
    assert (bundle / "order").read_text().split() == ["pre", "cloud", "net", "done"]


def _digest(path: Path) -> str:
    import hashlib

    return hashlib.sha256(path.read_bytes()).hexdigest()


def test_stage_digest_mismatch_blocks_every_stage(tmp_path, monkeypatch):
    bundle = _bundle(tmp_path)
    monkeypatch.setenv(node_files.ROOTS_ENV, str(tmp_path))
    monkeypatch.setenv(node_files.STATE_ENV, str(tmp_path / "state"))
    result = node_files.execute(
        {
            "bundle_dir": str(bundle),
            "stages": [
                {
                    "phase": "preinit",
                    "script": "preinit.sh",
                    "sha256": "0" * 64,
                }
            ],
        }
    )
    assert result["status"] == "failed"
    assert result["error_code"] == "NODE_FILES_DIGEST_MISMATCH"
    assert result["side_effects"] is False
    assert not (bundle / "order").exists()


def test_matching_stage_digest_runs_normally(tmp_path, monkeypatch):
    bundle = _bundle(tmp_path)
    monkeypatch.setenv(node_files.ROOTS_ENV, str(tmp_path))
    monkeypatch.setenv(node_files.STATE_ENV, str(tmp_path / "state"))
    result = node_files.execute(
        {
            "bundle_dir": str(bundle),
            "stages": [
                {
                    "phase": "preinit",
                    "script": "preinit.sh",
                    "sha256": _digest(bundle / "preinit.sh"),
                }
            ],
        }
    )
    assert result["status"] == "succeeded", result
    assert (bundle / "order").read_text().split() == ["pre"]


def test_manifest_checksums_cover_scripts_outside_the_stage_list(tmp_path, monkeypatch):
    bundle = _bundle(tmp_path)
    helper = bundle / "common.sh"
    helper.write_text('echo helper >> "$NODE_FILES_ROOT/order"\n', encoding="utf-8")
    (bundle / "manifest.yaml").write_text(
        "stages:\n"
        "  - phase: preinit\n"
        "    script: preinit.sh\n"
        "checksums:\n"
        f'  common.sh: "{"0" * 64}"\n',
        encoding="utf-8",
    )
    monkeypatch.setenv(node_files.ROOTS_ENV, str(tmp_path))
    monkeypatch.setenv(node_files.STATE_ENV, str(tmp_path / "state"))
    result = node_files.execute({"bundle_dir": str(bundle)})
    assert result["status"] == "failed"
    assert result["error_code"] == "NODE_FILES_DIGEST_MISMATCH"
    assert result["integrity"]["mismatches"][0]["script"] == "common.sh"
    assert not (bundle / "order").exists()


def test_manifest_checksum_paths_stay_inside_the_bundle(tmp_path, monkeypatch):
    bundle = _bundle(tmp_path)
    (bundle / "manifest.yaml").write_text(
        "stages:\n"
        "  - phase: preinit\n"
        "    script: preinit.sh\n"
        "checksums:\n"
        f'  ../outside.sh: "{"0" * 64}"\n',
        encoding="utf-8",
    )
    monkeypatch.setenv(node_files.ROOTS_ENV, str(tmp_path))
    with pytest.raises(node_files.NodeFilesError) as raised:
        node_files.execute({"bundle_dir": str(bundle)})
    assert raised.value.code == "NODE_FILES_CHECKSUM_INVALID"


def test_inspect_reports_manifest_integrity(tmp_path, monkeypatch):
    bundle = _bundle(tmp_path)
    (bundle / "manifest.yaml").write_text(
        "stages:\n"
        "  - phase: preinit\n"
        "    script: preinit.sh\n"
        "checksums:\n"
        f'  preinit.sh: "{_digest(bundle / "preinit.sh")}"\n',
        encoding="utf-8",
    )
    monkeypatch.setenv(node_files.ROOTS_ENV, str(tmp_path))
    result = node_files.inspect_bundle({"bundle_dir": str(bundle)})
    assert result["checksum_count"] == 1
    assert result["checksum_ok"] is True


def test_target_agent_runs_a_bundle_installed_in_the_node_image(tmp_path, monkeypatch):
    import hashlib

    bundle = _bundle(tmp_path)
    digest = hashlib.sha256(b"image").hexdigest()
    image_root = tmp_path / "image-node-files"
    image_root.mkdir()
    (image_root / digest).mkdir()
    (image_root / digest / "preinit.sh").write_text(
        'echo image >> "$NODE_FILES_ROOT/order"\n', encoding="utf-8"
    )
    (image_root / digest / "manifest.yaml").write_text(
        "stages:\n  - phase: preinit\n    script: preinit.sh\n", encoding="utf-8"
    )
    monkeypatch.setenv(node_files.ROOTS_ENV, f"{image_root}:{tmp_path}")
    monkeypatch.setenv(node_files.STATE_ENV, str(tmp_path / "state"))
    monkeypatch.setenv(node_files.IMAGE_ROOT_ENV, str(image_root))
    result = node_files.execute(
        {
            "bundle_sha256": digest,
            "bundle_url": "https://console.example.com/not-fetched",
            "stages": [{"phase": "preinit", "script": "preinit.sh"}],
        }
    )
    assert result["status"] == "succeeded", result
    assert result["side_effects"] is True
    assert (image_root / digest / "order").read_text().split() == ["image"]


def test_target_agent_never_downloads_when_the_image_lacks_the_digest(tmp_path, monkeypatch):
    bundle = _bundle(tmp_path)
    monkeypatch.setenv(node_files.ROOTS_ENV, str(tmp_path))
    monkeypatch.setenv(node_files.IMAGE_ROOT_ENV, str(tmp_path / "image-empty"))
    (tmp_path / "image-empty").mkdir()
    with pytest.raises(node_files.NodeFilesError) as raised:
        node_files.execute(
            {
                "bundle_sha256": "c" * 64,
                "bundle_url": "https://console.example.com/not-fetched",
                "stages": [{"phase": "preinit", "script": "preinit.sh"}],
            }
        )
    assert raised.value.code == "NODE_FILES_BUNDLE_NOT_PROVISIONED"
