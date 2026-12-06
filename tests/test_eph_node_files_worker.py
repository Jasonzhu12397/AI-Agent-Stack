from __future__ import annotations
import shutil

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


def test_prefers_the_bundle_baked_into_the_node_image(tmp_path, monkeypatch):
    bundle = _bundle(tmp_path, monkeypatch)
    digest = "a" * 64
    image_root = tmp_path / "image-node-files"
    shutil.copytree(bundle, image_root / digest)
    result = runtime_worker.execute(
        "eph.node_files.inspect",
        {"bundle_sha256": digest, "bundle_url": "https://console.example.com/never-used"},
        str(image_root),
    )
    assert result["status"] == "succeeded", result
    assert result["bundle_dir"] == str((image_root / digest).resolve())


def test_refuses_to_download_when_the_image_lacks_the_bundle(tmp_path, monkeypatch):
    _bundle(tmp_path, monkeypatch)
    image_root = tmp_path / "image-node-files"
    image_root.mkdir()
    result = runtime_worker.execute(
        "eph.node_files.inspect",
        {
            "bundle_sha256": "b" * 64,
            "bundle_url": "https://console.example.com/should-not-be-fetched",
        },
        str(image_root),
    )
    assert result["status"] == "failed"
    assert result["error_code"] == "NODE_FILES_BUNDLE_NOT_PROVISIONED"
    assert result["side_effects"] is False


def test_reports_only_valid_bundles_installed_in_the_image(tmp_path):
    from pathlib import Path

    digest = "d" * 64
    (tmp_path / digest).mkdir()
    (tmp_path / digest / "manifest.yaml").write_text("stages: []\n", encoding="utf-8")
    (tmp_path / "not-a-digest").mkdir()
    (tmp_path / ("e" * 64)).mkdir()
    (tmp_path / ("f" * 64)).write_text("file, not a directory", encoding="utf-8")
    linked = tmp_path / ("a" * 64)
    linked.symlink_to(tmp_path / digest)
    assert runtime_worker.installed_bundle_digests(str(tmp_path)) == [digest]
