from __future__ import annotations

import hashlib

import pytest

from apps.target_agent import node_files
from packages import agent_memory
from packages.node_files_runner import NodeFilesError


@pytest.fixture(autouse=True)
def agent_state(tmp_path, monkeypatch):
    monkeypatch.setenv(agent_memory.MEMORY_ENV, str(tmp_path / "memory"))
    monkeypatch.setenv(node_files.STATE_ENV, str(tmp_path / "state"))
    monkeypatch.setenv(node_files.ROOTS_ENV, str(tmp_path))
    monkeypatch.setenv(node_files.IMAGE_ROOT_ENV, str(tmp_path / "image"))
    return tmp_path


def test_a_bundle_url_is_never_downloaded(tmp_path):
    digest = hashlib.sha256(b"not-an-installed-bundle").hexdigest()
    with pytest.raises(NodeFilesError) as error:
        node_files.inspect_bundle(
            {
                "bundle_url": "https://console.example.com/bundle.tar.gz",
                "bundle_sha256": digest,
            }
        )
    assert error.value.code == "NODE_FILES_BUNDLE_NOT_PROVISIONED"
    assert not (tmp_path / "state" / "bundles").exists()


def test_an_installed_image_bundle_is_used_without_a_url(tmp_path):
    digest = hashlib.sha256(b"installed").hexdigest()
    bundle = tmp_path / "image" / digest
    bundle.mkdir(parents=True)
    (bundle / "manifest.yaml").write_text(
        "stages:\n  - phase: preinit\n    script: pre.sh\n", encoding="utf-8"
    )
    (bundle / "pre.sh").write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
    result = node_files.inspect_bundle({"bundle_sha256": digest})
    assert result["manifest"] == "manifest.yaml"
    assert any(item["script"] == "pre.sh" for item in result["scripts"])
