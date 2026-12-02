-- A conversation that runs on the external_ai boundary may name the registered
-- agent it delegates to. Empty means "the project's earliest enabled agent".
ALTER TABLE core_agentchatthread ADD COLUMN external_agent_id TEXT NULL;
