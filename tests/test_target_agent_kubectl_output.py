import os
import stat
import sys
import tempfile
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from apps.target_agent.kubectl_runner import run_kubectl  # noqa: E402


def fake_kubectl(directory: str, body: str) -> None:
    path = Path(directory) / "kubectl"
    path.write_text("#!/bin/sh\n" + body, encoding="utf-8")
    path.chmod(path.stat().st_mode | stat.S_IXUSR)


def test_large_stdout_is_rejected_while_the_process_is_running(monkeypatch):
    with tempfile.TemporaryDirectory() as directory:
        fake_kubectl(
            directory,
            'exec python3 -c \'import sys; sys.stdout.buffer.write(b"x" * 5000000)\'\n',
        )
        monkeypatch.setenv("PATH", f"{directory}:{os.environ['PATH']}")
        result = run_kubectl(["get", "pods"], timeout=30, max_output_bytes=64 * 1024)
        assert result["error"] == "KUBECTL_OUTPUT_LIMIT_EXCEEDED"
        assert result["output_bytes"] > 64 * 1024


def test_large_stderr_is_rejected_too(monkeypatch):
    with tempfile.TemporaryDirectory() as directory:
        fake_kubectl(
            directory,
            'exec python3 -c \'import sys; sys.stderr.buffer.write(b"y" * 5000000)\'\n',
        )
        monkeypatch.setenv("PATH", f"{directory}:{os.environ['PATH']}")
        result = run_kubectl(["get", "pods"], timeout=30, max_output_bytes=64 * 1024)
        assert result["error"] == "KUBECTL_OUTPUT_LIMIT_EXCEEDED"
        assert result["output_bytes"] > 64 * 1024


def test_normal_output_and_timeout_still_work(monkeypatch):
    with tempfile.TemporaryDirectory() as directory:
        fake_kubectl(directory, "printf 'ok'\n")
        monkeypatch.setenv("PATH", f"{directory}:{os.environ['PATH']}")
        result = run_kubectl(["get", "pods"], timeout=5, max_output_bytes=4096)
        assert result["available"] is True
        assert result["stdout"] == "ok"

        fake_kubectl(directory, "sleep 10\n")
        result = run_kubectl(["get", "pods"], timeout=1, max_output_bytes=4096)
        assert result["error"] == "TimeoutExpired"
