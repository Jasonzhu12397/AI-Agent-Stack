# Execution boundaries

A conversation runs in exactly one execution boundary. The composer offers five,
but they are not five labels over one executor: each key selects a different
executor, a different tool surface and a different availability rule. The server
owns all three, so a client cannot display "Target cluster" while the request is
served by the cloud control plane.

| Key | Boundary | Executor | Tool surface | Availability |
| --- | --- | --- | --- | --- |
| `external_ai` | External AI | registered external agent (registry in `core_externalagent`) | none | at least one enabled external agent |
| `cloud` | Cloud control plane | platform worker | planning, inventory, deployments, commands, registry, scheduler | always (this process) |
| `eph` | EPH bootstrap | `eph_node` agent | nodes, deployments, commands, deployment preflight | an online `eph_node` with a heartbeat inside 120 s |
| `target` | Target cluster | `target_cluster` agent | nodes, deployments, commands, registry, command creation | an online `target_cluster` with a heartbeat inside 120 s |
| `local` | Local machine | `local_runner` agent | `local_system_info`, `local_disk_usage` only | an online `local_runner` with a heartbeat inside 120 s |

## Enforcement points

1. `POST/PATCH .../agent-chat/threads/` rejects unknown keys with
   `INVALID_EXECUTION_TARGET` and unconnected boundaries with
   `EXECUTION_TARGET_UNAVAILABLE` (HTTP 409). The selected key is stored on
   `core_agentchatthread.execution_target`, so a reload restores it.
2. `scheduled_api` applies the same key set and availability check when a job is
   created or retargeted.
3. The system prompt states the boundary, so the model does not describe EPH work
   from a Target conversation.
4. `chat_tools::definitions_for` offers only the boundary's tools, and
   `chat_tools::execute` refuses anything else with
   `TOOL_NOT_ALLOWED_FOR_TARGET`. Offering and execution read the same allowlist.
5. `GET .../execution-targets/` reports live availability per boundary; the
   composer disables what the server marks unavailable and shows the reason.

## External AI delegation

A thread on `external_ai` stores `external_agent_id`. Creation and retargeting
validate it through the same registry rule as scheduled jobs (same tenant and
project, enabled, connectivity test passed), and `POST .../messages/` delegates
to that agent through `external_ai_gateway`. A schedule stores its own
`external_agent_id`; when it runs, `scheduled_run` writes the id onto the thread
it creates or refreshes, so a nightly job cannot silently reach a different
agent.

Every attempt is persisted in `core_externalagenttask` with agent, status,
prompt, response, error and timestamps. `GET .../external-agent-tasks/` returns
the last 50 rows; the External AI page shows them with outcome counts and median
latency, and an operator can open one to read the exact response. The chat
receipt on an external turn carries the agent, task id, status and failure code.
No monetary cost is shown because third-party pricing is not modelled.

## Switching

A thread keeps the boundary it was created under. Switching in the composer
starts a new conversation rather than rewriting an existing thread, so history
from one boundary never appears to have run in another.

## Not covered yet

- Asynchronous external agents that accept a task and answer only by callback:
  the callback endpoint exists, but a 202 response without an output field is
  still treated as a failed delegation.
- External call cost in the budget system.
- EPH → Target handover tooling inside chat beyond command dispatch.
- Real-hardware acceptance; availability reflects enrolment and heartbeats, not a
  provisioning success.
