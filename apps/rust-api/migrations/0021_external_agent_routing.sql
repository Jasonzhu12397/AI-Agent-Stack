-- Routing order for automatic delegation. A higher priority is tried first;
-- equal priorities fall back to the oldest registration. The default keeps
-- existing rows behaving exactly as before.
ALTER TABLE core_externalagent ADD COLUMN priority INTEGER NOT NULL DEFAULT 0;
