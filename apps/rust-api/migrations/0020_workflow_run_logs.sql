CREATE TABLE core_workflowrunlog (
    id TEXT NOT NULL PRIMARY KEY,
    workflow_run_id TEXT NOT NULL REFERENCES core_workflowrun (id),
    level VARCHAR(16) NOT NULL,
    message TEXT NOT NULL,
    node_id VARCHAR(120) NULL,
    metadata TEXT NOT NULL DEFAULT '{}',
    created_at TIMESTAMP NOT NULL
);
CREATE INDEX core_workflowrunlog_run_idx ON core_workflowrunlog (workflow_run_id, created_at);
