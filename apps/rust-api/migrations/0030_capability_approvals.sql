CREATE TABLE IF NOT EXISTS core_capabilityapproval (
  id VARCHAR(64) PRIMARY KEY,
  tenant_id VARCHAR(64) NOT NULL,
  project_id VARCHAR(64) NOT NULL,
  requester_id BIGINT NOT NULL,
  capability VARCHAR(120) NOT NULL,
  plugin_key VARCHAR(120) NOT NULL,
  installation_id VARCHAR(64),
  arguments_hash CHAR(64) NOT NULL,
  status VARCHAR(24) NOT NULL,
  reason TEXT NOT NULL DEFAULT '',
  approved_by BIGINT,
  created_at TIMESTAMP NOT NULL,
  expires_at TIMESTAMP NOT NULL,
  approved_at TIMESTAMP,
  consumed_at TIMESTAMP
);
CREATE INDEX IF NOT EXISTS core_capabilityapproval_tenant_status
  ON core_capabilityapproval (tenant_id, status, created_at);
