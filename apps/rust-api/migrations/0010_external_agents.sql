-- External AI registry: third-party agents and remote agent platforms, kept
-- separate from model providers. Credentials are sealed with the platform key
-- and never returned by reads.
CREATE TABLE IF NOT EXISTS core_externalagent (
    id TEXT NOT NULL PRIMARY KEY,
    tenant_id TEXT NOT NULL,
    project_id TEXT NOT NULL,
    name VARCHAR(120) NOT NULL,
    base_url VARCHAR(500) NOT NULL,
    protocol VARCHAR(32) NOT NULL,
    auth_type VARCHAR(32) NOT NULL,
    sealed_secret TEXT NOT NULL,
    capabilities TEXT NOT NULL,
    enabled INTEGER NOT NULL,
    last_status VARCHAR(24) NOT NULL,
    last_error VARCHAR(200) NOT NULL,
    last_tested_at TIMESTAMP NULL,
    created_at TIMESTAMP NOT NULL,
    updated_at TIMESTAMP NOT NULL,
    created_by_id INTEGER NOT NULL,
    CONSTRAINT uniq_external_agent_name UNIQUE (project_id, name)
);
