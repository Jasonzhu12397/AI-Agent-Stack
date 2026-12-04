-- The product targets bare-metal Metal3/Ironic only. Drop the retired
-- provider-backed cloud VM inventory; VM metrics now come from Agent telemetry.
DROP TABLE IF EXISTS core_cloudvminstance;
