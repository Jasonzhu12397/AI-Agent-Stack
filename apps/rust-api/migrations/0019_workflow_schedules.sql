CREATE TABLE core_workflowschedule (
    id TEXT NOT NULL PRIMARY KEY,
    workflow_id TEXT NOT NULL REFERENCES core_workflowdefinition (id),
    tenant_id TEXT NOT NULL REFERENCES core_tenant (id),
    project_id TEXT NOT NULL REFERENCES core_project (id),
    cron VARCHAR(120) NOT NULL,
    input_data TEXT NOT NULL,
    enabled INTEGER NOT NULL DEFAULT 1,
    created_by_id INTEGER NOT NULL REFERENCES platform_users (id),
    next_run_at TIMESTAMP NOT NULL,
    last_run_at TIMESTAMP NULL,
    created_at TIMESTAMP NOT NULL,
    updated_at TIMESTAMP NOT NULL
);
CREATE INDEX core_workflowschedule_due_idx ON core_workflowschedule (enabled, next_run_at);
