//! Platform tools a chat turn can call, ported from the old chat tool registry.
//!
//! These read the project's own rows; nothing is inferred or fabricated. A
//! missing deployment is an error code the model can relay to the operator.

use serde_json::{json, Value};
use sqlx::{AnyPool, Row};

/// OpenAI tool definitions offered with every platform chat completion.
pub fn definitions() -> Vec<Value> {
    vec![
        json!({
            "type": "function",
            "function": {
                "name": "stack_list_nodes",
                "description": "List the enrolled agent nodes of this project with type, status and last seen time. Use it before recommending any deployment step.",
                "parameters": {
                    "type": "object",
                    "properties": {"limit": {"type": "integer", "minimum": 1, "maximum": 50}},
                },
            },
        }),
        json!({
            "type": "function",
            "function": {
                "name": "stack_list_deployments",
                "description": "List cluster deployments of this project with their live control-plane status (preflight, planning, plan ready, provisioning, workers ready, target agent).",
                "parameters": {
                    "type": "object",
                    "properties": {"limit": {"type": "integer", "minimum": 1, "maximum": 20}},
                },
            },
        }),
        json!({
            "type": "function",
            "function": {
                "name": "stack_get_deployment",
                "description": "Read one cluster deployment by id or cluster name: status, plan hash, the preflight (network readiness, Ironic workload warnings) and the plan phases.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "deployment_id": {"type": "string", "description": "Deployment UUID"},
                        "cluster_name": {"type": "string", "description": "Cluster name to look up"},
                    },
                },
            },
        }),
        json!({
            "type": "function",
            "function": {
                "name": "stack_list_commands",
                "description": "List the recent agent commands of this project with node, type, status and error.",
                "parameters": {
                    "type": "object",
                    "properties": {"limit": {"type": "integer", "minimum": 1, "maximum": 50}},
                },
            },
        }),
        json!({
            "type": "function",
            "function": {
                "name": "stack_list_registry_images",
                "description": "List the registry images of this project with digest, stage and scan status.",
                "parameters": {
                    "type": "object",
                    "properties": {"limit": {"type": "integer", "minimum": 1, "maximum": 50}},
                },
            },
        }),
        json!({
            "type": "function",
            "function": {
                "name": "stack_list_scheduled_jobs",
                "description": "List the scheduled chat jobs of this project with cadence and next run time.",
                "parameters": {
                    "type": "object",
                    "properties": {"limit": {"type": "integer", "minimum": 1, "maximum": 50}},
                },
            },
        }),
    ]
}

fn limit(arguments: &Value, default: i64, max: i64) -> i64 {
    arguments
        .get("limit")
        .and_then(Value::as_i64)
        .filter(|value| (1..=max).contains(value))
        .unwrap_or(default)
}

fn text(value: Option<String>) -> Value {
    value.map(Value::String).unwrap_or(Value::Null)
}

async fn list_nodes(
    pool: &AnyPool,
    tenant_id: &str,
    project_id: &str,
    arguments: &Value,
) -> Result<Value, (String, String)> {
    let limit = limit(arguments, 20, 50);
    let rows = sqlx::query(
        "SELECT CAST(node.id AS TEXT) AS id, node.name, node.node_type, node.status, \
         node.cluster_name, node.agent_version, CAST(node.last_seen_at AS TEXT) AS last_seen \
         FROM core_agentnode node WHERE CAST(node.tenant_id AS TEXT) = ? \
         AND CAST(node.project_id AS TEXT) = ? ORDER BY node.name LIMIT ?",
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(limit)
    .fetch_all(pool)
    .await
    .map_err(|error| ("DATABASE_ERROR".to_string(), error.to_string()))?;
    let nodes: Vec<Value> = rows
        .iter()
        .map(|row| {
            let column = |name: &str| row.try_get::<Option<String>, _>(name).ok().flatten();
            json!({
                "id": column("id").unwrap_or_default(),
                "name": column("name").unwrap_or_default(),
                "node_type": column("node_type").unwrap_or_default(),
                "status": column("status").unwrap_or_default(),
                "cluster_name": column("cluster_name"),
                "agent_version": column("agent_version"),
                "last_seen_at": text(column("last_seen")),
            })
        })
        .collect();
    Ok(json!({"ok": true, "count": nodes.len(), "nodes": nodes}))
}

async fn list_deployments(
    pool: &AnyPool,
    tenant_id: &str,
    project_id: &str,
    arguments: &Value,
) -> Result<Value, (String, String)> {
    let limit = limit(arguments, 10, 20);
    let rows = sqlx::query(
        "SELECT CAST(deployment.id AS TEXT) AS id, deployment.cluster_name, deployment.status, \
         deployment.kubernetes_version, CAST(deployment.created_at AS TEXT) AS created, \
         eph.name AS eph_node, target.name AS target_node \
         FROM core_clusterdeployment deployment \
         JOIN core_agentnode eph ON CAST(eph.id AS TEXT) = CAST(deployment.eph_node_id AS TEXT) \
         LEFT JOIN core_agentnode target ON CAST(target.id AS TEXT) = CAST(deployment.target_node_id AS TEXT) \
         WHERE CAST(deployment.tenant_id AS TEXT) = ? AND CAST(deployment.project_id AS TEXT) = ? \
         ORDER BY deployment.created_at DESC, deployment.id DESC LIMIT ?",
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(limit)
    .fetch_all(pool)
    .await
    .map_err(|error| ("DATABASE_ERROR".to_string(), error.to_string()))?;
    let deployments: Vec<Value> = rows
        .iter()
        .map(|row| {
            let column = |name: &str| row.try_get::<Option<String>, _>(name).ok().flatten();
            json!({
                "id": column("id").unwrap_or_default(),
                "cluster_name": column("cluster_name").unwrap_or_default(),
                "status": column("status").unwrap_or_default(),
                "kubernetes_version": column("kubernetes_version").unwrap_or_default(),
                "eph_node": column("eph_node"),
                "target_node": column("target_node"),
                "created_at": text(column("created")),
            })
        })
        .collect();
    Ok(json!({"ok": true, "count": deployments.len(), "deployments": deployments}))
}

async fn list_commands(
    pool: &AnyPool,
    tenant_id: &str,
    project_id: &str,
    arguments: &Value,
) -> Result<Value, (String, String)> {
    let limit = limit(arguments, 10, 50);
    let rows = sqlx::query(
        "SELECT CAST(command.id AS TEXT) AS id, node.name AS node, command.command_type, \
         command.status, CAST(command.created_at AS TEXT) AS created, \
         CAST(command.error AS TEXT) AS error_text \
         FROM core_agentcommand command \
         JOIN core_agentnode node ON CAST(node.id AS TEXT) = CAST(command.node_id AS TEXT) \
         WHERE CAST(command.tenant_id AS TEXT) = ? AND CAST(command.project_id AS TEXT) = ? \
         ORDER BY command.created_at DESC, command.id DESC LIMIT ?",
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(limit)
    .fetch_all(pool)
    .await
    .map_err(|error| ("DATABASE_ERROR".to_string(), error.to_string()))?;
    let commands: Vec<Value> = rows
        .iter()
        .map(|row| {
            let column = |name: &str| row.try_get::<Option<String>, _>(name).ok().flatten();
            json!({
                "id": column("id").unwrap_or_default(),
                "node": column("node"),
                "command_type": column("command_type").unwrap_or_default(),
                "status": column("status").unwrap_or_default(),
                "created_at": text(column("created")),
                "error": parse_object(column("error_text").as_ref()),
            })
        })
        .collect();
    Ok(json!({"ok": true, "count": commands.len(), "commands": commands}))
}

async fn list_registry_images(
    pool: &AnyPool,
    tenant_id: &str,
    project_id: &str,
    arguments: &Value,
) -> Result<Value, (String, String)> {
    let limit = limit(arguments, 20, 50);
    let rows = sqlx::query(
        "SELECT image.name, image.digest, image.status, image.stage, image.scan_status, \
         image.category, image.signed FROM core_registryimage image \
         WHERE CAST(image.tenant_id AS TEXT) = ? AND CAST(image.project_id AS TEXT) = ? \
         ORDER BY image.category, image.name, image.created_at DESC LIMIT ?",
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(limit)
    .fetch_all(pool)
    .await
    .map_err(|error| ("DATABASE_ERROR".to_string(), error.to_string()))?;
    let images: Vec<Value> = rows
        .iter()
        .map(|row| {
            let column = |name: &str| row.try_get::<Option<String>, _>(name).ok().flatten();
            json!({
                "name": column("name").unwrap_or_default(),
                "digest": column("digest").unwrap_or_default(),
                "status": column("status").unwrap_or_default(),
                "stage": column("stage").unwrap_or_default(),
                "scan_status": column("scan_status").unwrap_or_default(),
                "category": column("category").unwrap_or_default(),
                "signed": row.try_get::<bool, _>("signed").or_else(|_| row.try_get::<i64, _>("signed").map(|v| v != 0)).unwrap_or(false),
            })
        })
        .collect();
    Ok(json!({"ok": true, "count": images.len(), "images": images}))
}

async fn list_scheduled_jobs(
    pool: &AnyPool,
    tenant_id: &str,
    project_id: &str,
    arguments: &Value,
) -> Result<Value, (String, String)> {
    let limit = limit(arguments, 20, 50);
    let rows = sqlx::query(
        "SELECT CAST(job.id AS TEXT) AS id, job.name, job.cadence, job.hour, job.weekday, \
         job.status, CAST(job.next_run_at AS TEXT) AS next_run, CAST(job.last_run_at AS TEXT) AS last_run, \
         job.last_error_code FROM core_scheduledchatjob job \
         WHERE CAST(job.tenant_id AS TEXT) = ? AND CAST(job.project_id AS TEXT) = ? \
         ORDER BY job.created_at DESC, job.id DESC LIMIT ?",
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(limit)
    .fetch_all(pool)
    .await
    .map_err(|error| ("DATABASE_ERROR".to_string(), error.to_string()))?;
    let jobs: Vec<Value> = rows
        .iter()
        .map(|row| {
            let column = |name: &str| row.try_get::<Option<String>, _>(name).ok().flatten();
            json!({
                "id": column("id").unwrap_or_default(),
                "name": column("name").unwrap_or_default(),
                "cadence": column("cadence").unwrap_or_default(),
                "hour": row.try_get::<i64, _>("hour").unwrap_or(0),
                "weekday": row.try_get::<i64, _>("weekday").unwrap_or(0),
                "enabled": column("status").as_deref() == Some("enabled"),
                "next_run_at": text(column("next_run")),
                "last_run_at": text(column("last_run")),
                "last_error_code": column("last_error_code").unwrap_or_default(),
            })
        })
        .collect();
    Ok(json!({"ok": true, "count": jobs.len(), "jobs": jobs}))
}

fn parse_object(value: Option<&String>) -> Value {
    value
        .and_then(|text| serde_json::from_str::<Value>(text).ok())
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}))
}

async fn get_deployment(
    pool: &AnyPool,
    tenant_id: &str,
    project_id: &str,
    arguments: &Value,
) -> Result<Value, (String, String)> {
    let deployment_id = arguments
        .get("deployment_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let cluster_name = arguments
        .get("cluster_name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let sql = "SELECT CAST(deployment.id AS TEXT) AS id, deployment.cluster_name, deployment.status, \
         deployment.kubernetes_version, deployment.plan_hash, CAST(deployment.created_at AS TEXT) AS created, \
         CAST(deployment.started_at AS TEXT) AS started, CAST(deployment.finished_at AS TEXT) AS finished, \
         CAST(deployment.error AS TEXT) AS error_text, CAST(deployment.spec AS TEXT) AS spec_text, \
         CAST(deployment.plan_result AS TEXT) AS plan_text, CAST(deployment.preflight_result AS TEXT) AS preflight_text, \
         eph.name AS eph_node, target.name AS target_node \
         FROM core_clusterdeployment deployment \
         JOIN core_agentnode eph ON CAST(eph.id AS TEXT) = CAST(deployment.eph_node_id AS TEXT) \
         LEFT JOIN core_agentnode target ON CAST(target.id AS TEXT) = CAST(deployment.target_node_id AS TEXT) \
         WHERE CAST(deployment.tenant_id AS TEXT) = ? AND CAST(deployment.project_id AS TEXT) = ? \
           AND (CAST(deployment.id AS TEXT) = ? OR deployment.cluster_name = ?) \
         ORDER BY deployment.created_at DESC, deployment.id DESC LIMIT 1";
    let row = sqlx::query(sql)
        .bind(tenant_id)
        .bind(project_id)
        .bind(deployment_id.unwrap_or(""))
        .bind(cluster_name.unwrap_or(""))
        .fetch_optional(pool)
        .await
        .map_err(|error| ("DATABASE_ERROR".to_string(), error.to_string()))?;
    let Some(row) = row else {
        return Err((
            "DEPLOYMENT_NOT_FOUND".into(),
            "Pass deployment_id or cluster_name of a deployment in this project.".into(),
        ));
    };
    let column = |name: &str| row.try_get::<Option<String>, _>(name).ok().flatten();
    let spec = parse_object(column("spec_text").as_ref());
    let plan = parse_object(column("plan_text").as_ref());
    let preflight = parse_object(column("preflight_text").as_ref());
    let networks: Vec<Value> = spec
        .get("infra_network_profile")
        .and_then(|profile| profile.get("networks"))
        .and_then(Value::as_array)
        .map(|networks| {
            networks
                .iter()
                .filter_map(|network| network.get("name").cloned())
                .collect()
        })
        .unwrap_or_default();
    let phases: Vec<Value> = plan
        .get("steps")
        .and_then(Value::as_array)
        .map(|steps| {
            steps
                .iter()
                .filter_map(|step| step.get("action").or_else(|| step.get("phase")).cloned())
                .take(20)
                .collect()
        })
        .unwrap_or_default();
    Ok(json!({
        "ok": true,
        "deployment": {
            "id": column("id").unwrap_or_default(),
            "cluster_name": column("cluster_name").unwrap_or_default(),
            "status": column("status").unwrap_or_default(),
            "kubernetes_version": column("kubernetes_version").unwrap_or_default(),
            "plan_hash": column("plan_hash"),
            "eph_node": column("eph_node"),
            "target_node": column("target_node"),
            "created_at": text(column("created")),
            "started_at": text(column("started")),
            "finished_at": text(column("finished")),
            "error": parse_object(column("error_text").as_ref()),
            "spec": {
                "control_plane_replicas": spec.get("control_plane_replicas").cloned().unwrap_or(Value::Null),
                "worker_replicas": spec.get("worker_replicas").cloned().unwrap_or(Value::Null),
                "namespace": spec.get("namespace").cloned().unwrap_or(Value::Null),
                "networks": networks,
            },
            "preflight": {
                "network_readiness": preflight.get("network_readiness").cloned().unwrap_or(Value::Null),
                "ironic_workload": preflight.get("ironic_workload").cloned().unwrap_or(Value::Null),
                "network_defaults": preflight.get("network_defaults").cloned().unwrap_or(Value::Null),
            },
            "plan_phases": phases,
        },
    }))
}

/// Execute one platform tool; errors are codes the model can relay verbatim.
pub async fn execute(
    pool: &AnyPool,
    tenant_id: &str,
    project_id: &str,
    name: &str,
    arguments: &Value,
) -> Result<Value, (String, String)> {
    match name {
        "stack_list_nodes" => list_nodes(pool, tenant_id, project_id, arguments).await,
        "stack_list_deployments" => list_deployments(pool, tenant_id, project_id, arguments).await,
        "stack_get_deployment" => get_deployment(pool, tenant_id, project_id, arguments).await,
        "stack_list_commands" => list_commands(pool, tenant_id, project_id, arguments).await,
        "stack_list_registry_images" => {
            list_registry_images(pool, tenant_id, project_id, arguments).await
        }
        "stack_list_scheduled_jobs" => {
            list_scheduled_jobs(pool, tenant_id, project_id, arguments).await
        }
        _ => Err((
            "UNKNOWN_TOOL".into(),
            format!("{name} is not a platform tool of this project."),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_offered_tool_names_a_function_and_parameters() {
        for definition in definitions() {
            assert_eq!(definition["type"], json!("function"));
            assert!(definition["function"]["name"].is_string());
            assert_eq!(
                definition["function"]["parameters"]["type"],
                json!("object")
            );
        }
        assert_eq!(definitions().len(), 6);
    }

    #[test]
    fn limits_are_clamped_to_the_declared_range() {
        assert_eq!(limit(&json!({"limit": 0}), 10, 20), 10);
        assert_eq!(limit(&json!({"limit": 99}), 10, 20), 10);
        assert_eq!(limit(&json!({"limit": 7}), 10, 20), 7);
    }
}
