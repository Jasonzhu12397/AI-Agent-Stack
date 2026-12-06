-- Node images carry reviewed bundles. Agents report the digests installed on
-- the host so the control plane can refuse a dispatch for a digest the image
-- does not contain.
ALTER TABLE core_agentnode ADD COLUMN node_bundle_digests TEXT NOT NULL DEFAULT '[]';
