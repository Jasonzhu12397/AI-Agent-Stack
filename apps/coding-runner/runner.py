#!/usr/bin/env python3
"""Coding Workbench runner.

The platform owns the queue and the evidence. This process owns execution:
it claims one coding run, prepares an isolated Git checkout, invokes the
configured coding agent, then reports the diff, test output, commit and pull
request back to the control plane.

The agent command is configuration, not source code. It is split with
``shlex`` and executed without a shell, so operators can point the runner at
Pi agent or any other CLI without editing this file. Supported placeholders:

    {prompt}   objective plus base branch instructions
    {repo}     absolute path of the checkout
    {run_id}   identifier of the claimed run

Environment:
    CODING_API_BASE          e.g. https://console.example.com
    CODING_RUNNER_TOKEN      repository-scoped cw_ token
    CODING_RUNNER_ID         stable runner name, default coding-runner
    CODING_WORK_ROOT         checkout root, default ~/.coding-workbench
    CODING_AGENT_COMMAND     required, e.g. "pi run --cwd {repo} {prompt}"
    CODING_TEST_COMMAND      optional, e.g. "cargo test"
    CODING_POLL_SECONDS      idle poll interval, default 15
    CODING_PR_COMMAND        optional, receives {repo} and {run_id}
"""

from __future__ import annotations

import json
import os
import shlex
import subprocess
import sys
import time
import urllib.error
import urllib.request
from pathlib import Path
from typing import Any


class RunnerError(RuntimeError):
    """A failure that should be reported on the coding run."""


def env(name: str, default: str = "") -> str:
    return os.environ.get(name, default).strip()


def api_base() -> str:
    value = env("CODING_API_BASE").rstrip("/")
    if not value:
        raise RunnerError("CODING_API_BASE is required.")
    return value


def headers() -> dict[str, str]:
    token = env("CODING_RUNNER_TOKEN")
    if not token:
        raise RunnerError("CODING_RUNNER_TOKEN is required.")
    return {
        "Content-Type": "application/json",
        "X-Coding-Runner-Token": token,
        "X-Coding-Runner-Id": env("CODING_RUNNER_ID", "coding-runner"),
    }


def call(method: str, path: str, payload: dict[str, Any] | None = None) -> dict[str, Any]:
    body = json.dumps(payload).encode("utf-8") if payload is not None else None
    request = urllib.request.Request(
        f"{api_base()}{path}", data=body, headers=headers(), method=method
    )
    try:
        with urllib.request.urlopen(request, timeout=60) as response:
            raw = response.read()
            if response.status == 204 or not raw:
                return {}
            return json.loads(raw.decode("utf-8"))
    except urllib.error.HTTPError as error:
        detail = error.read().decode("utf-8", "replace")
        raise RunnerError(f"{method} {path} failed with {error.code}: {detail}") from error
    except urllib.error.URLError as error:
        raise RunnerError(f"{method} {path} failed: {error.reason}") from error


def log(run_id: str, message: str, level: str = "info") -> None:
    try:
        call(
            "POST",
            f"/api/v1/coding/runs/{run_id}/events/",
            {"level": level, "message": message[:2000]},
        )
    except RunnerError as error:
        # A dropped log line must not kill the coding work itself.
        print(f"warning: {error}", file=sys.stderr)


def run_command(
    command: str,
    values: dict[str, str],
    cwd: Path,
    check: bool = True,
    timeout: int = 3600,
) -> subprocess.CompletedProcess[str]:
    parts = shlex.split(command, posix=True)
    if not parts:
        raise RunnerError("Configured command is empty.")
    expanded = [part.format(**values) for part in parts]
    try:
        result = subprocess.run(
            expanded,
            cwd=str(cwd),
            text=True,
            capture_output=True,
            timeout=timeout,
            check=False,
        )
    except FileNotFoundError as error:
        raise RunnerError(f"Command not found: {expanded[0]}") from error
    except subprocess.TimeoutExpired as error:
        raise RunnerError(f"Command timed out after {timeout}s: {expanded[0]}") from error
    if check and result.returncode != 0:
        detail = (result.stderr or result.stdout or "").strip()[-2000:]
        raise RunnerError(f"{expanded[0]} exited {result.returncode}: {detail}")
    return result


def git(repo: Path, *arguments: str) -> str:
    result = run_command(
        "git " + " ".join(shlex.quote(argument) for argument in arguments),
        {},
        repo,
        timeout=600,
    )
    return (result.stdout or "").strip()


def prepare_checkout(remote_url: str, branch: str, run_id: str, work_root: Path) -> Path:
    repo = work_root / run_id
    work_root.mkdir(parents=True, exist_ok=True)
    if repo.exists():
        git(repo, "fetch", "--prune", "origin", branch)
        git(repo, "checkout", "--force", branch)
        git(repo, "reset", "--hard", f"origin/{branch}")
        git(repo, "clean", "-fdx")
        return repo
    run_command(
        "git clone --single-branch --branch " + shlex.quote(branch) + " "
        + shlex.quote(remote_url) + " " + shlex.quote(str(repo)),
        {},
        work_root,
        timeout=1800,
    )
    return repo


def collect_diff(repo: Path) -> str:
    git(repo, "add", "-A")
    diff = git(repo, "diff", "--cached", "--no-color")
    if diff:
        return diff
    return git(repo, "diff", "--no-color", "HEAD")


def current_commit(repo: Path) -> str:
    try:
        return git(repo, "rev-parse", "HEAD")
    except RunnerError:
        return ""


def execute_run(claim: dict[str, Any], work_root: Path) -> None:
    run = claim.get("run") or {}
    run_id = str(run.get("id") or "")
    repository = claim.get("repository") or {}
    remote_url = str(repository.get("remote_url") or "")
    base_branch = str(claim.get("base_branch") or repository.get("default_branch") or "main")
    objective = str(claim.get("objective") or run.get("objective") or "")
    if not run_id or not remote_url or not objective:
        raise RunnerError("Claim payload is missing run, repository or objective.")

    log(run_id, f"Preparing checkout for {remote_url} ({base_branch}).")
    repo = prepare_checkout(remote_url, base_branch, run_id, work_root)
    prompt = (
        f"Objective:\n{objective}\n\n"
        f"Repository: {repo}\nBase branch: {base_branch}\n"
        "Keep changes focused. Run the repository tests before finishing."
    )
    agent_command = env("CODING_AGENT_COMMAND")
    if not agent_command:
        raise RunnerError("CODING_AGENT_COMMAND is required.")
    log(run_id, "Invoking the coding agent.")
    agent = run_command(
        agent_command,
        {"prompt": prompt, "repo": str(repo), "run_id": run_id},
        repo,
        check=False,
        timeout=7200,
    )
    agent_output = ((agent.stdout or "") + (agent.stderr or "")).strip()
    if agent_output:
        log(run_id, "Agent output:\n" + agent_output[-6000:])

    test_report = ""
    test_command = env("CODING_TEST_COMMAND")
    if test_command:
        log(run_id, "Running the test command.")
        tests = run_command(
            test_command,
            {"prompt": prompt, "repo": str(repo), "run_id": run_id},
            repo,
            check=False,
            timeout=3600,
        )
        test_report = ((tests.stdout or "") + (tests.stderr or "")).strip()[-524288:]
    if agent.returncode != 0:
        raise RunnerError(
            f"Coding agent exited {agent.returncode}: {agent_output[-2000:]}"
        )

    diff = collect_diff(repo)
    if not diff:
        raise RunnerError("Coding agent produced no diff.")
    # A commit id is evidence only when the agent actually committed. Staged
    # but uncommitted changes keep the field empty instead of pointing at the
    # base commit and pretending the diff was committed.
    commit_sha = "" if git(repo, "status", "--porcelain") else current_commit(repo)

    pull_request_url = ""
    pr_command = env("CODING_PR_COMMAND")
    if pr_command:
        pr = run_command(
            pr_command,
            {"prompt": prompt, "repo": str(repo), "run_id": run_id},
            repo,
            check=False,
            timeout=900,
        )
        pull_request_url = (pr.stdout or "").strip().splitlines()[-1] if pr.stdout else ""
        if pr.returncode != 0:
            log(run_id, "Pull request command failed: " + (pr.stderr or "")[-1000:], "warning")

    call(
        "POST",
        f"/api/v1/coding/runs/{run_id}/complete/",
        {
            "status": "succeeded",
            "diff": diff,
            "test_report": test_report,
            "commit_sha": commit_sha,
            "pull_request_url": pull_request_url,
        },
    )


def fail_run(run_id: str, error: str) -> None:
    try:
        call(
            "POST",
            f"/api/v1/coding/runs/{run_id}/complete/",
            {"status": "failed", "error": error[-4000:]},
        )
    except RunnerError as report_error:
        print(f"error: could not report failure: {report_error}", file=sys.stderr)


def main() -> int:
    work_root = Path(env("CODING_WORK_ROOT", str(Path.home() / ".coding-workbench")))
    poll_seconds = max(2, int(env("CODING_POLL_SECONDS", "15") or "15"))
    while True:
        try:
            claim = call("POST", "/api/v1/coding/runner/claim/")
            if not claim:
                time.sleep(poll_seconds)
                continue
            run_id = str((claim.get("run") or {}).get("id") or "")
            try:
                execute_run(claim, work_root)
            except RunnerError as error:
                if run_id:
                    log(run_id, str(error), "error")
                    fail_run(run_id, str(error))
                else:
                    print(f"error: {error}", file=sys.stderr)
        except RunnerError as error:
            print(f"error: {error}", file=sys.stderr)
            time.sleep(poll_seconds)
        except KeyboardInterrupt:
            return 0


if __name__ == "__main__":
    sys.exit(main())
