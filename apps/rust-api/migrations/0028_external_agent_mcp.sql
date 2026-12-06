-- 0028_external_agent_mcp
--
-- An external MCP server can expose several prompt tools. The operator may pin
-- one by name; an empty value lets the gateway discover a single unambiguous
-- prompt tool.
ALTER TABLE "core_externalagent" ADD COLUMN "tool_name" varchar(120) NOT NULL DEFAULT '';
