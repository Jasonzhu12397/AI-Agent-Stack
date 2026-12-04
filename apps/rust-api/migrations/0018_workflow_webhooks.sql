CREATE TABLE core_workflowwebhook (
    id TEXT NOT NULL PRIMARY KEY,
    workflow_id TEXT NOT NULL REFERENCES core_workflowdefinition (id),
    tenant_id TEXT NOT NULL REFERENCES core_tenant (id),
    project_id TEXT NOT NULL REFERENCES core_project (id),
    token_hash VARCHAR(64) NOT NULL UNIQUE,
    label VARCHAR(120) NOT NULL DEFAULT '',
    enabled INTEGER NOT NULL DEFAULT 1,
    created_by_id INTEGER NOT NULL REFERENCES platform_users (id),
    created_at TIMESTAMP NOT NULL,
    updated_at TIMESTAMP NOT NULL,
    last_triggered_at TIMESTAMP NULL
);
CREATE INDEX core_workflowwebhook_workflow_idx ON core_workflowwebhook (workflow_id);
