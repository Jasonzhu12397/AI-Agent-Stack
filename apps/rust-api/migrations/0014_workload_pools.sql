CREATE TABLE core_workloadpool (
    id TEXT NOT NULL PRIMARY KEY,
    tenant_id TEXT NOT NULL,
    project_id TEXT NOT NULL,
    name varchar(80) NOT NULL,
    role varchar(16) NOT NULL,
    selector_type varchar(16) NOT NULL,
    selector_value TEXT NOT NULL,
    description TEXT NOT NULL,
    created_at TIMESTAMP NOT NULL,
    updated_at TIMESTAMP NOT NULL
);
CREATE UNIQUE INDEX uniq_workloadpool_project_name ON core_workloadpool (project_id, name);
