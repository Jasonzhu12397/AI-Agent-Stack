-- Commands created before the mutating set was routed through approval were
-- left queued with no approved plan hash. Park them at the approval gate so
-- an Agent that is already online cannot claim and execute them after upgrade.
UPDATE core_agentcommand
SET status = 'waiting_approval',
    updated_at = CURRENT_TIMESTAMP
WHERE status = 'queued'
  AND approved_at IS NULL
  AND CAST(approved_plan_hash AS TEXT) = ''
  AND command_type IN (
    'eph.node_files.execute',
    'eph.memory.forget',
    'eph.memory.import',
    'target.capi.pivot',
    'target.worker.provision',
    'target.node_files.execute',
    'target.memory.forget',
    'target.memory.import',
    'target.eph.cleanup',
    'cluster.scale',
    'cluster.worker.repair',
    'target.network.upgrade',
    'target.network.rollback'
  );
