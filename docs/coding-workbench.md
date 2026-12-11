# Coding Workbench

Qoderwork is an external desktop product. It is not a dependency or a module in
this repository, so replacing it is not a deletion commit. The Coding Workbench
owns the lifecycle that Qoderwork used to own: repositories, queued coding
objectives, runner leases, execution evidence and review.

## Responsibilities

| Surface | Owner |
|---|---|
| Conversation, memory and intent | Personal Agent |
| Multi-step planning and tool use | Pi agent |
| Browser and desktop actions | Openclaw |
| Repository edit, tests and commit | Coding runner (this directory) |
| Queue, lease, audit and evidence | Rust API + Vue console |

The control plane never executes arbitrary commands. A runner claims a run with
a repository-scoped token, works in its own checkout, and reports a diff and test
report back. This keeps the API replaceable and the runner sandboxable.

## Data model

Migration `0034_coding_workbench` adds three tables:

- `core_codingrepository`: name, HTTPS remote, default branch, SHA-256 of the
  runner token. The token itself is returned once and is never stored.
- `core_codingrun`: objective, base branch, status, idempotency key, runner
  lease, commit, pull request, diff and test report.
- `core_codingrunevent`: append-only runner log ordered by sequence.

A run is `queued`, `running`, `succeeded`, `failed` or `cancelled`. A runner
claim is an atomic conditional update on `queued`; a claim older than the
15-minute lease returns the run to `queued` on the next claim. A runner whose
lease expired cannot append events or complete work another runner now owns.

## API

Authenticated, project-editor surfaces:

| Method | Path |
|---|---|
| GET/POST | `/api/v1/tenants/{tenant}/projects/{project}/coding/repositories/` |
| POST | `/api/v1/tenants/{tenant}/projects/{project}/coding/repositories/{id}/rotate-token/` |
| GET/POST | `/api/v1/tenants/{tenant}/projects/{project}/coding/runs/` |
| GET | `/api/v1/coding/runs/{run_id}/` |
| GET | `/api/v1/coding/runs/{run_id}/events/` |
| POST | `/api/v1/coding/runs/{run_id}/cancel/` |
| POST | `/api/v1/coding/runs/{run_id}/review/` |
| POST | `/api/v1/coding/runs/{run_id}/retry/` |

Runner surfaces, authenticated by `X-Coding-Runner-Token` plus a stable
`X-Coding-Runner-Id`:

| Method | Path | Purpose |
|---|---|---|
| POST | `/api/v1/coding/runner/claim/` | Lease one queued run; `204` when idle |
| POST | `/api/v1/coding/runs/{run_id}/events/` | Append a log line and renew the lease |
| POST | `/api/v1/coding/runs/{run_id}/complete/` | Report `succeeded` or `failed` with evidence |

## Review gate

A succeeded run is not automatically accepted. It enters `review_status =
pending`, and a project editor decides `approve` or `reject` with an optional
note of up to 2000 characters. The decision is one-shot: a second review on the
same run returns `409`, so a later reviewer cannot overwrite the first
decision's audit record. Approval means the evidence is ready to merge;
rejection means the objective must be regenerated.

## Retry

Retry queues a new run and never edits the source evidence. Only `failed`,
`cancelled`, or `succeeded + rejected` runs are retryable; anything else
returns `409`. The new run copies the repository, objective and base branch and
records `retry_of` pointing at the source. Its derived idempotency key
(`retry:{source_run_id}`) allows exactly one retry per source run: repeating the
call returns the existing retry with `200` instead of queueing a duplicate.

Creating a run requires `Idempotency-Key`. Reusing the key with the same
repository, objective and base branch returns the original run; a different
request returns `409`.

Remote URLs must be credential-free HTTPS without query or fragment. Branch
names reject Git ref syntax such as `..`, `~`, `^`, `:`, `?`, `*`, `[` and
backslash. Diffs are capped at 2 MiB and test reports at 512 KiB.

## Runner

`apps/coding-runner/runner.py` is a dependency-free reference runner. It clones
or refreshes an isolated checkout, invokes a configured coding agent without a
shell, runs the declared tests, captures the staged diff and reports completion.

```bash
export CODING_API_BASE=https://console.example.com
export CODING_RUNNER_TOKEN=cw_...
export CODING_RUNNER_ID=pi-agent
export CODING_AGENT_COMMAND='pi run --cwd {repo} {prompt}'
export CODING_TEST_COMMAND='cargo test'
python3 apps/coding-runner/runner.py
```

`CODING_PR_COMMAND` is optional; its last stdout line is stored as the pull
request URL. The runner is idempotent across retries: the checkout path is the
run id, a retried run fetches and resets the same path.

## Remaining gap

The control plane and runner protocol are covered by automated tests. A live
Pi agent invocation, a real private repository credential flow and an actual
pull request against GitHub remain environment verification, not CI claims.
