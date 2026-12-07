-- 0032_mcp_security
--
-- Third-party MCP servers are treated as untrusted until reviewed. The source
-- commit pins the reviewed repository revision, host_confirmed records the
-- operator's explicit confirmation of the remote origin, and schema_scan keeps
-- the last screening report for audit.
ALTER TABLE "core_externalagent" ADD COLUMN "source_url" text NOT NULL DEFAULT '';
ALTER TABLE "core_externalagent" ADD COLUMN "source_commit" varchar(64) NOT NULL DEFAULT '';
ALTER TABLE "core_externalagent" ADD COLUMN "host_confirmed" integer NOT NULL DEFAULT 0;
ALTER TABLE "core_externalagent" ADD COLUMN "schema_scan" text NOT NULL DEFAULT '{}';
ALTER TABLE "core_externalagent" ADD COLUMN "schema_digest" varchar(64) NOT NULL DEFAULT '';
ALTER TABLE "core_agentplugindefinition" ADD COLUMN "mcp_security" text NOT NULL DEFAULT '{}';
