# Chat workspace and scheduled turns

This document describes the current Rust-backed platform API and web studio.
It replaces the former Python/Django API description; no Django runtime,
management command, ORM model, or identity migration path is supported.

## Runtime ownership

- `apps/rust-api` is the sole SaaS/API backend.
- `apps/web-studio` is the browser application.
- Infrastructure agents under `apps/*agent` are independent execution
  components; they do not provide a second SaaS API.
- The Rust API owns authentication, tenant and project authorization,
  chat orchestration, workflow execution, plugin governance, billing,
  scheduled work, audit events, and persistence.

## Chat and agent execution

Chat, Agent and Workflow model requests must use the shared Rust model
runtime and its provider configuration. UI state is not evidence that a
provider call succeeded: model usage, tool calls, errors and execution status
must be persisted from the actual runtime result.

Thread settings, attachments, knowledge references and tool permissions are
tenant- and project-scoped. Tool execution must resolve an installed connector
and its granted capabilities on the server; client-provided tool names or
capabilities are never authorization.

## Scheduled work

Scheduled jobs are dispatched by the Rust API worker. Job claiming must be
idempotent and persisted before execution so multiple workers cannot execute
the same due job concurrently. Failed turns must persist an error code and
must not be reported as successful.

## Local execution

Local computer operations are served by the separately deployed local runner.
The Rust agent-runtime API enrolls the runner and issues its bearer credential.
The runner executes only the commands explicitly implemented by its own
policy; the SaaS API does not embed a Python/Django management process.

## Connector catalog

Connector definitions are data in `deploy/agent-plugins/catalog.json`.
Installation, capability grants, credential resolution, risk policy,
invocation and audit are handled by the Rust plugin/MCP subsystems. Built-in
connectors must use the same server-side validation and audit path as
externally hosted connectors.

## Authentication and persistence

The Rust identity subsystem owns users, credentials, sessions and
authorization. There is no import from Django's `auth_user` table and no
legacy account migration command. Existing installations must use the
supported Rust identity provisioning and recovery procedures; do not restore
a Django compatibility layer.

## Validation

The Rust API integration tests are under `apps/rust-api/tests`. Web unit
tests, type checking and production builds are under `apps/web-studio`.
Infrastructure-agent tests validate their own execution contracts. A feature
is complete only when its server-side behavior, authorization boundaries,
persistence and failure paths are tested—not merely when a UI control exists.
