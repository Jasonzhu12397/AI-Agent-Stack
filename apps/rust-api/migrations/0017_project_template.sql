-- Project templates are a creation-time preset. The project stays a normal
-- tenant-scoped project; the template only records which capability preset
-- seeded it so the console can show its intended scope without inventing
-- connectors or credentials that were never configured.
ALTER TABLE core_project ADD COLUMN template VARCHAR(64) NULL;
