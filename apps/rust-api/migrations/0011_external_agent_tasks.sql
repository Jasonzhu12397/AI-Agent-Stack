CREATE TABLE core_externalagenttask (
    id TEXT NOT NULL PRIMARY KEY,
    tenant_id TEXT NOT NULL,
    project_id TEXT NOT NULL,
    agent_id TEXT NOT NULL,
    thread_id TEXT NULL,
    status varchar(24) NOT NULL,
    prompt TEXT NOT NULL,
    request TEXT NOT NULL,
    response TEXT NOT NULL,
    error varchar(200) NOT NULL,
    callback_token_hash char(64) NOT NULL,
    idempotency_key varchar(120) NOT NULL,
    deadline_at TIMESTAMP NOT NULL,
    created_at TIMESTAMP NOT NULL,
    updated_at TIMESTAMP NOT NULL,
    completed_at TIMESTAMP NULL,
    CONSTRAINT uniq_external_task_idempotency UNIQUE (project_id, idempotency_key)
);
CREATE INDEX core_externalagenttask_scope_idx ON core_externalagenttask (tenant_id, project_id, created_at);
