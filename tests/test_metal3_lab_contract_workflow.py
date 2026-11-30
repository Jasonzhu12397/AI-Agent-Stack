from __future__ import annotations

import argparse
from pathlib import Path
from uuid import uuid4

import yaml

from tools.metal3_lab_readiness import build_report


def test_lab_contract_workflow_runs_existing_test_file() -> None:
    workflow_path = Path(".github/workflows/metal3-lab-contract.yml")
    workflow = yaml.safe_load(workflow_path.read_text(encoding="utf-8"))
    steps = workflow["jobs"]["contract"]["steps"]
    test_step = next(step for step in steps if step.get("name") == "Workflow contract tests")
    command = test_step["run"]
    assert "tests/test_metal3_lab_contract_workflow.py" in command
    assert "tests/test_metal3_lab_workflow_contract.py" not in command
    assert Path("tests/test_metal3_lab_contract_workflow.py").is_file()


def test_readiness_report_fails_closed_when_kubeconfigs_are_missing(tmp_path: Path) -> None:
    report = build_report(
        argparse.Namespace(
            project_id=str(uuid4()),
            control_plane_replicas="3",
            worker_replicas="4",
            eph_kubeconfig=str(tmp_path / "missing-eph"),
            target_kubeconfig=str(tmp_path / "missing-target"),
            acceptance_tool="tools/metal3_acceptance.py",
        )
    )
    assert report["ready"] is False
    assert "eph.present" in report["failed_checks"]
    assert "target.present" in report["failed_checks"]
    assert report["skipped_stages"]


def test_readiness_report_accepts_valid_kubeconfig_shapes(tmp_path: Path) -> None:
    kubeconfig = tmp_path / "valid.kubeconfig"
    kubeconfig.write_text(
        "apiVersion: v1\n"
        "kind: Config\n"
        "clusters:\n"
        "- name: lab\n"
        "  cluster:\n"
        "    server: https://10.0.0.1:6443\n"
        "contexts:\n"
        "- name: lab\n"
        "  context: {cluster: lab, user: lab}\n"
        "users:\n"
        "- name: lab\n"
        "  user: {token: redacted}\n"
        "current-context: lab\n",
        encoding="utf-8",
    )
    report = build_report(
        argparse.Namespace(
            project_id=str(uuid4()),
            control_plane_replicas="3",
            worker_replicas="4",
            eph_kubeconfig=str(kubeconfig),
            target_kubeconfig=str(kubeconfig),
            acceptance_tool="tools/metal3_acceptance.py",
        )
    )
    assert report["ready"] is True
    assert report["failed_checks"] == []
    assert report["skipped_stages"] == []
    assert "not evidence of a bare-metal deployment" in report["note"]
