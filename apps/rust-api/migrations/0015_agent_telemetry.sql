CREATE TABLE core_agenttelemetry (
    id TEXT NOT NULL PRIMARY KEY,
    tenant_id TEXT NOT NULL,
    project_id TEXT NOT NULL,
    node_id TEXT NOT NULL,
    captured_at TEXT NOT NULL,
    host_cpu_pct REAL,
    host_memory_pct REAL,
    host_disk_pct REAL,
    vm_total INTEGER NOT NULL,
    vm_running INTEGER NOT NULL,
    k8s_total INTEGER NOT NULL,
    k8s_ready INTEGER NOT NULL,
    detail TEXT NOT NULL
);
CREATE INDEX idx_agenttelemetry_project_time ON core_agenttelemetry (project_id, captured_at);
