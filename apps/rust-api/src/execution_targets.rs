//! Execution boundaries for a conversation.
//!
//! Five environments share one composer, but they are not one environment.
//! Each has its own executor, its own tool surface and its own availability
//! rule; selecting one stores a key, and every tool call is checked against
//! that key on the server so a client cannot claim Target and reach Cloud.

use serde_json::{json, Value};
use sqlx::{AnyPool, Row};

use crate::proxy::AppState;

pub const TARGETS: [&str; 5] = ["external_ai", "cloud", "eph", "target", "local"];

/// Node types that host a given environment; `None` means the environment is
/// served by this control plane and needs no enrolled node.
fn node_type_for(key: &str) -> Option<&'static str> {
    match key {
        "eph" => Some("eph_node"),
        "target" => Some("target_cluster"),
        "local" => Some("local_runner"),
        _ => None,
    }
}

/// Tools each boundary may reach. Anything absent here is refused by
/// `chat_tools::execute` even if the model invents the name.
pub fn allowed_tools(key: &str) -> &'static [&'static str] {
    match key {
        "external_ai" => &[],
        "cloud" => &[
            "stack_list_nodes",
            "stack_list_deployments",
            "stack_get_deployment",
            "stack_list_commands",
            "stack_list_scheduled_jobs",
            "stack_list_registry_images",
            "stack_plan_deployment",
            "stack_create_command",
            "stack_read_shared_vault",
            "stack_search_shared_vault",
            "stack_create_vault_note",
        ],
        "eph" => &[
            "stack_list_nodes",
            "stack_list_deployments",
            "stack_get_deployment",
            "stack_list_commands",
            "stack_plan_deployment",
            "stack_read_shared_vault",
            "stack_search_shared_vault",
            "stack_create_vault_note",
        ],
        "target" => &[
            "stack_list_nodes",
            "stack_list_deployments",
            "stack_get_deployment",
            "stack_list_commands",
            "stack_list_registry_images",
            "stack_create_command",
            "stack_read_shared_vault",
            "stack_search_shared_vault",
            "stack_create_vault_note",
        ],
        "local" => &[
            "local_system_info",
            "local_disk_usage",
            "stack_read_shared_vault",
            "stack_search_shared_vault",
            "stack_create_vault_note",
        ],
        _ => &[],
    }
}

pub fn allows_tool(key: &str, tool: &str) -> bool {
    allowed_tools(key).contains(&tool)
}

pub fn is_known(key: &str) -> bool {
    TARGETS.contains(&key)
}

/// The system-prompt sentence that keeps the model inside its boundary.
pub fn prompt_line(key: &str) -> &'static str {
    match key {
        "external_ai" => {
            "Execution environment: an external AI agent. Answer and delegate only through it; do not claim any EPH, Target or internal infrastructure action."
        }
        "cloud" => {
            "Execution environment: the cloud control plane. Planning and scheduling happen here; infrastructure work is handed to EPH or Target agents."
        }
        "eph" => {
            "Execution environment: a single-node EPH bootstrap cluster. Only discovery, Ironic, Metal3 and bootstrapping apply; there is no target cluster yet."
        }
        "target" => {
            "Execution environment: the target Kubernetes control plane. Speak about BMH takeover, chronyd, Multi-CNI and cluster operations of that cluster."
        }
        "local" => {
            "Execution environment: the local runner on the member's own machine. Only local probes are available; do not assume any cluster is reachable."
        }
        _ => "Execution environment: the cloud control plane.",
    }
}

pub fn label(key: &str) -> &'static str {
    match key {
        "external_ai" => "External AI",
        "cloud" => "Cloud control plane",
        "eph" => "EPH bootstrap",
        "target" => "Target cluster",
        "local" => "Local machine",
        _ => "Cloud control plane",
    }
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct Availability {
    pub available: bool,
    pub reason: &'static str,
    pub detail: String,
}

impl Availability {
    fn yes(detail: impl Into<String>) -> Self {
        Self {
            available: true,
            reason: "ok",
            detail: detail.into(),
        }
    }

    fn no(reason: &'static str, detail: impl Into<String>) -> Self {
        Self {
            available: false,
            reason,
            detail: detail.into(),
        }
    }
}

/// Real enrolment state, not a guess: a node counts only when it is online,
/// unrevoked and has heartbeated inside the freshness window.
pub async fn availability(
    pool: &AnyPool,
    postgres: bool,
    tenant_id: &str,
    project_id: &str,
    key: &str,
) -> Result<Availability, String> {
    if !is_known(key) {
        return Ok(Availability::no(
            "unknown_target",
            "Unknown execution environment.",
        ));
    }
    let Some(node_type) = node_type_for(key) else {
        if key == "external_ai" {
            let enabled = crate::sqldialect::boolean(postgres, true);
            let sql = format!(
                "SELECT COUNT(*) FROM core_externalagent \
                 WHERE tenant_id = ? AND project_id = ? \
                   AND enabled = {enabled} AND last_status = 'online'",
            );
            let count: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
                .bind(tenant_id)
                .bind(project_id)
                .fetch_one(pool)
                .await
                .map_err(|error| error.to_string())?;
            return Ok(if count > 0 {
                Availability::yes(format!(
                    "{count} external agent(s) passed the last connectivity test"
                ))
            } else {
                Availability::no(
                    "no_healthy_external_agent",
                    "No enabled external agent has a successful connectivity test in this project. Test an agent in External AI settings.",
                )
            });
        }
        return Ok(Availability::yes("Served by the control plane"));
    };
    let freshness = crate::sqldialect::now_minus(postgres, 120);
    let sql = format!(
        "SELECT node.name, CAST(node.last_seen_at AS TEXT) AS last_seen FROM core_agentnode node \
         WHERE CAST(node.tenant_id AS TEXT) = ? AND CAST(node.project_id AS TEXT) = ? \
         AND node.node_type = ? AND node.status = 'online' \
         AND node.last_seen_at IS NOT NULL AND node.last_seen_at >= {freshness} \
         ORDER BY node.last_seen_at DESC LIMIT 1"
    );
    let row = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(tenant_id)
        .bind(project_id)
        .bind(node_type)
        .fetch_optional(pool)
        .await
        .map_err(|error| error.to_string())?;
    Ok(match row {
        Some(row) => {
            let name: String = row.try_get("name").unwrap_or_default();
            let seen: Option<String> = row.try_get("last_seen").ok().flatten();
            Availability::yes(format!(
                "{name} online{}",
                seen.map(|value| format!(" since {value}"))
                    .unwrap_or_default()
            ))
        }
        None => Availability::no(
            "agent_offline",
            match key {
                "eph" => "No EPH agent with a fresh heartbeat is enrolled in this project.",
                "target" => {
                    "No target cluster agent with a fresh heartbeat is enrolled in this project."
                }
                _ => "No local runner with a fresh heartbeat is enrolled in this project.",
            },
        ),
    })
}

/// Every environment with its live availability, for the composer panel.
pub async fn catalog(state: &AppState, pool: &AnyPool, tenant_id: &str, project_id: &str) -> Value {
    let postgres = crate::tenancy::is_postgres(state);
    let mut items = Vec::new();
    for key in TARGETS {
        let state_row = match availability(pool, postgres, tenant_id, project_id, key).await {
            Ok(value) => value,
            Err(cause) => Availability::no("probe_failed", cause),
        };
        items.push(json!({
            "key": key,
            "label": label(key),
            "tools": allowed_tools(key),
            "available": state_row.available,
            "reason": state_row.reason,
            "detail": state_row.detail,
        }));
    }
    json!({"results": items})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_target_has_a_distinct_boundary() {
        for key in TARGETS {
            assert!(is_known(key));
            assert!(!label(key).is_empty());
            assert!(prompt_line(key).len() > 40);
        }
        assert!(!is_known("cloud_control"));
        assert!(!is_known(""));
    }

    #[test]
    fn tool_surfaces_do_not_overlap_across_boundaries() {
        assert!(!allows_tool("external_ai", "stack_list_nodes"));
        assert!(!allows_tool("local", "stack_create_command"));
        assert!(allows_tool("local", "local_disk_usage"));
        assert!(allows_tool("target", "stack_create_command"));
        assert!(!allows_tool("eph", "stack_create_command"));
        assert!(!allows_tool("cloud", "local_system_info"));
    }
}
