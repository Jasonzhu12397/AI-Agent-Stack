//! Fingerprint for a cluster deployment plan.
//!
//! `core_clusterdeployment.plan_hash` is NOT NULL in both schemas, and two
//! entry points build deployment rows: the REST create endpoint and the chat
//! tool `stack_plan_deployment`. They must agree on how the hash is derived,
//! otherwise the same plan looks different depending on who queued it.

/// SHA-256 over the canonical JSON of the spec.
///
/// `serde_json::Map` keeps keys sorted, so the encoding is stable regardless of
/// the order the caller wrote the object in.
pub fn plan_hash(spec: &serde_json::Value) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(serde_json::to_string(spec).unwrap_or_default().as_bytes());
    format!("{:x}", hasher.finalize())
}

#[cfg(test)]
mod tests {
    use super::plan_hash;
    use serde_json::json;

    #[test]
    fn ignores_key_order() {
        let left = json!({"cluster_name": "c1", "kubernetes_version": "v1.31.0"});
        let right = json!({"kubernetes_version": "v1.31.0", "cluster_name": "c1"});
        assert_eq!(plan_hash(&left), plan_hash(&right));
        assert_eq!(plan_hash(&left).len(), 64);
    }

    #[test]
    fn distinguishes_different_plans() {
        assert_ne!(
            plan_hash(&json!({"kubernetes_version": "v1.31.0"})),
            plan_hash(&json!({"kubernetes_version": "v1.32.0"})),
        );
    }
}
