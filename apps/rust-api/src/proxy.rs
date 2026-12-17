use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use serde_json::{json, Value};
use tower::Layer as _;

use crate::config::Config;

use std::collections::HashMap;
use std::time::{Duration, Instant};

#[derive(Clone)]
pub struct AppState {
    pub config: Config,
    pub identity_pool: Option<sqlx::AnyPool>,
    pub client: reqwest::Client,
    connector_calls: std::sync::Arc<std::sync::Mutex<HashMap<String, (Instant, u64)>>>,
}

const CONNECTOR_WINDOW: Duration = Duration::from_secs(60);

/// Returns `Err(retry_after_seconds)` when a tenant has exhausted its connector
/// invocation allowance for the current one-minute window. A limit of zero
/// disables the guard for deployments that police traffic elsewhere.
fn check_connector_rate(
    calls: &mut HashMap<String, (Instant, u64)>,
    tenant: &str,
    limit: u64,
    now: Instant,
) -> Result<(), u64> {
    if limit == 0 || tenant.is_empty() {
        return Ok(());
    }
    if calls.len() > 1024 {
        calls.retain(|_, (start, _)| now.duration_since(*start) < CONNECTOR_WINDOW);
    }
    let entry = calls.entry(tenant.to_string()).or_insert((now, 0));
    if now.duration_since(entry.0) >= CONNECTOR_WINDOW {
        *entry = (now, 0);
    }
    if entry.1 >= limit {
        let elapsed = now.duration_since(entry.0).as_secs();
        return Err(60u64.saturating_sub(elapsed).max(1));
    }
    entry.1 += 1;
    Ok(())
}

impl AppState {
    /// Count one connector invocation for the tenant or report how long the
    /// caller should wait. The counter is in-process and intentionally cheap;
    /// it is a safety valve, not a billing meter.
    pub fn allow_connector_call(&self, tenant: &str) -> Result<(), u64> {
        let limit = self.config.connector_rate_limit_per_minute;
        let mut calls = match self.connector_calls.lock() {
            Ok(calls) => calls,
            Err(poisoned) => poisoned.into_inner(),
        };
        check_connector_rate(&mut calls, tenant, limit, Instant::now())
    }
}

/// SQLite refuses to open a database file that does not exist yet, so a
/// fresh `sqlite:///data/app.db` deployment used to die in the migration
/// ledger with "(code: 14) unable to open database file". Touch the file (and
/// its directory) before the lazy pool is handed out.
pub fn prepare_sqlite_database(url: &str) -> Result<(), String> {
    let Some(rest) = url.strip_prefix("sqlite://") else {
        return Ok(());
    };
    let path = rest.split('?').next().unwrap_or("");
    if path.is_empty() || path.starts_with(":memory:") {
        return Ok(());
    }
    let path = std::path::Path::new(path);
    if path.exists() {
        return Ok(());
    }
    if let Some(parent) = path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
    }
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|error| format!("cannot create {}: {error}", path.display()))?;
    Ok(())
}

/// SQLite serialises writers. A pool full of idle readers against one file
/// surfaces as "(code: 5) database is locked" on ordinary saves, so the pool
/// stays small and every connection waits for the write lock instead of
/// failing, while WAL keeps reads from blocking that lock.
pub(crate) fn sqlite_pool_options() -> sqlx::any::AnyPoolOptions {
    sqlx::any::AnyPoolOptions::new()
        .max_connections(4)
        .acquire_timeout(std::time::Duration::from_secs(10))
        .after_connect(|connection, _| {
            Box::pin(async move {
                for pragma in [
                    "PRAGMA busy_timeout = 5000",
                    "PRAGMA journal_mode = WAL",
                    "PRAGMA synchronous = NORMAL",
                ] {
                    sqlx::query(pragma).execute(&mut *connection).await?;
                }
                Ok(())
            })
        })
}

impl AppState {
    pub fn new(config: Config) -> Result<Self, String> {
        let sqlite = config
            .database_url
            .as_deref()
            .is_some_and(|url| url.starts_with("sqlite"));
        let identity_pool = match &config.database_url {
            Some(url) => {
                prepare_sqlite_database(url)?;
                sqlx::any::install_default_drivers();
                let options = if sqlite {
                    sqlite_pool_options()
                } else {
                    sqlx::any::AnyPoolOptions::new()
                };
                Some(
                    options
                        .connect_lazy(url)
                        .map_err(|error| format!("DATABASE_URL is invalid: {error}"))?,
                )
            }
            None => None,
        };
        Ok(Self {
            config,
            identity_pool,
            client: reqwest::Client::new(),
            connector_calls: std::sync::Arc::new(std::sync::Mutex::new(HashMap::new())),
        })
    }

    pub async fn migrate_identity(&self) -> Result<(), String> {
        let Some(pool) = self.identity_pool.as_ref() else {
            return Err("DATABASE_URL is required to initialize Rust identity storage".into());
        };
        let sqlite = self
            .config
            .database_url
            .as_deref()
            .is_some_and(|url| url.starts_with("sqlite"));
        let identity: [(&str, &str); 3] = if sqlite {
            [
                (
                    "0001_rust_sessions",
                    include_str!("../migrations/0001_rust_sessions.sqlite.sql"),
                ),
                (
                    "0002_platform_identity",
                    include_str!("../migrations/0002_platform_identity.sqlite.sql"),
                ),
                (
                    "0003_platform_user_profiles",
                    include_str!("../migrations/0003_platform_user_profiles.sqlite.sql"),
                ),
            ]
        } else {
            [
                (
                    "0001_rust_sessions",
                    include_str!("../migrations/0001_rust_sessions.sql"),
                ),
                (
                    "0002_platform_identity",
                    include_str!("../migrations/0002_platform_identity.sql"),
                ),
                (
                    "0003_platform_user_profiles",
                    include_str!("../migrations/0003_platform_user_profiles.sql"),
                ),
            ]
        };
        let mut migrations = Vec::new();
        for (version, sql) in identity {
            migrations.push(crate::schema_migrations::Migration { version, sql });
        }
        migrations.push(crate::schema_migrations::Migration {
            version: crate::schema_migrations::BASELINE_VERSION,
            sql: if sqlite {
                include_str!("../migrations/0004_platform_schema.sql")
            } else {
                include_str!("../migrations/0004_platform_schema.postgres.sql")
            },
        });
        if !sqlite {
            migrations.push(crate::schema_migrations::Migration {
                version: "0005_realtime_notify",
                sql: include_str!("../migrations/0005_realtime_notify.sql"),
            });
        }
        migrations.push(crate::schema_migrations::Migration {
            version: "0006_admin_grants",
            sql: include_str!("../migrations/0006_admin_grants.sql"),
        });
        migrations.push(crate::schema_migrations::Migration {
            version: "0007_login_throttle",
            sql: include_str!("../migrations/0007_login_throttle.sql"),
        });
        migrations.push(crate::schema_migrations::Migration {
            version: "0008_admin_least_privilege",
            sql: include_str!("../migrations/0008_admin_least_privilege.sql"),
        });
        migrations.push(crate::schema_migrations::Migration {
            version: "0009_inbox_notifications",
            sql: include_str!("../migrations/0009_inbox_notifications.sql"),
        });
        migrations.push(crate::schema_migrations::Migration {
            version: "0010_external_agents",
            sql: include_str!("../migrations/0010_external_agents.sql"),
        });
        migrations.push(crate::schema_migrations::Migration {
            version: "0011_external_agent_tasks",
            sql: include_str!("../migrations/0011_external_agent_tasks.sql"),
        });
        migrations.push(crate::schema_migrations::Migration {
            version: "0012_chat_external_agent",
            sql: include_str!("../migrations/0012_chat_external_agent.sql"),
        });
        migrations.push(crate::schema_migrations::Migration {
            version: "0013_scheduled_external_agent",
            sql: include_str!("../migrations/0013_scheduled_external_agent.sql"),
        });
        migrations.push(crate::schema_migrations::Migration {
            version: "0014_workload_pools",
            sql: include_str!("../migrations/0014_workload_pools.sql"),
        });
        migrations.push(crate::schema_migrations::Migration {
            version: "0015_agent_telemetry",
            sql: include_str!("../migrations/0015_agent_telemetry.sql"),
        });
        migrations.push(crate::schema_migrations::Migration {
            version: "0016_drop_cloud_vm",
            sql: include_str!("../migrations/0016_drop_cloud_vm.sql"),
        });
        migrations.push(crate::schema_migrations::Migration {
            version: "0017_project_template",
            sql: include_str!("../migrations/0017_project_template.sql"),
        });
        migrations.push(crate::schema_migrations::Migration {
            version: "0018_workflow_webhooks",
            sql: include_str!("../migrations/0018_workflow_webhooks.sql"),
        });
        migrations.push(crate::schema_migrations::Migration {
            version: "0019_workflow_schedules",
            sql: include_str!("../migrations/0019_workflow_schedules.sql"),
        });
        migrations.push(crate::schema_migrations::Migration {
            version: "0020_workflow_run_logs",
            sql: include_str!("../migrations/0020_workflow_run_logs.sql"),
        });
        migrations.push(crate::schema_migrations::Migration {
            version: "0021_external_agent_routing",
            sql: include_str!("../migrations/0021_external_agent_routing.sql"),
        });
        migrations.push(crate::schema_migrations::Migration {
            version: "0022_subscription_plan_changes",
            sql: include_str!("../migrations/0022_subscription_plan_changes.sql"),
        });
        migrations.push(crate::schema_migrations::Migration {
            version: "0023_billing_tax_and_dunning",
            sql: include_str!("../migrations/0023_billing_tax_and_dunning.sql"),
        });
        migrations.push(crate::schema_migrations::Migration {
            version: "0024_invoice_snapshot",
            sql: include_str!("../migrations/0024_invoice_snapshot.sql"),
        });
        migrations.push(crate::schema_migrations::Migration {
            version: "0025_refund_tax_split",
            sql: include_str!("../migrations/0025_refund_tax_split.sql"),
        });
        migrations.push(crate::schema_migrations::Migration {
            version: "0026_node_bundles",
            sql: include_str!("../migrations/0026_node_bundles.sql"),
        });
        migrations.push(crate::schema_migrations::Migration {
            version: "0027_gate_mutating_commands",
            sql: include_str!("../migrations/0027_gate_mutating_commands.sql"),
        });
        migrations.push(crate::schema_migrations::Migration {
            version: "0028_external_agent_mcp",
            sql: include_str!("../migrations/0028_external_agent_mcp.sql"),
        });
        migrations.push(crate::schema_migrations::Migration {
            version: "0029_agent_node_bundle_digests",
            sql: include_str!("../migrations/0029_agent_node_bundle_digests.sql"),
        });
        migrations.push(crate::schema_migrations::Migration {
            version: "0030_capability_approvals",
            sql: include_str!("../migrations/0030_capability_approvals.sql"),
        });
        migrations.push(crate::schema_migrations::Migration {
            version: "0031_capability_approval_arguments",
            sql: include_str!("../migrations/0031_capability_approval_arguments.sql"),
        });
        migrations.push(crate::schema_migrations::Migration {
            version: "0032_mcp_security",
            sql: include_str!("../migrations/0032_mcp_security.sql"),
        });
        migrations.push(crate::schema_migrations::Migration {
            version: "0033_plugin_concurrency",
            sql: include_str!("../migrations/0033_plugin_concurrency.sql"),
        });
        migrations.push(crate::schema_migrations::Migration {
            version: "0034_coding_workbench",
            sql: include_str!("../migrations/0034_coding_workbench.sql"),
        });
        migrations.push(crate::schema_migrations::Migration {
            version: "0035_coding_review_and_retry",
            sql: include_str!("../migrations/0035_coding_review_and_retry.sql"),
        });
        if !sqlite {
            migrations.push(crate::schema_migrations::Migration {
                version: "0036_coding_text_timestamps",
                sql: include_str!("../migrations/0036_coding_text_timestamps.sql"),
            });
        }
        migrations.push(crate::schema_migrations::Migration {
            version: "0037_oidc_login",
            sql: include_str!("../migrations/0037_oidc_login.sql"),
        });
        migrations.push(crate::schema_migrations::Migration {
            version: "0038_tenant_invitations",
            sql: include_str!("../migrations/0038_tenant_invitations.sql"),
        });
        migrations.push(crate::schema_migrations::Migration {
            version: "0039_service_identities",
            sql: include_str!("../migrations/0039_service_identities.sql"),
        });
        migrations.push(crate::schema_migrations::Migration {
            version: "0040_capability_policies",
            sql: include_str!("../migrations/0040_capability_policies.sql"),
        });
        crate::schema_migrations::apply(pool, !sqlite, &migrations).await
    }
}

/// Trust only the socket peer, never a client-supplied forwarding header.
async fn peer_address_layer(
    mut request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    request.headers_mut().remove("x-agent-peer-ip");
    if let Some(axum::extract::ConnectInfo(peer)) = request
        .extensions()
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
    {
        if let Ok(value) = axum::http::HeaderValue::from_str(&peer.ip().to_string()) {
            request.headers_mut().insert("x-agent-peer-ip", value);
        }
    }
    next.run(request).await
}

async fn tenant_membership_guard(
    axum::extract::State(state): axum::extract::State<AppState>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    let path = request.uri().path();
    let Some(rest) = path.split_once("/api/v1/tenants/").map(|(_, rest)| rest) else {
        return next.run(request).await;
    };
    // Payment and OAuth provider callbacks are authenticated by their own
    // signed token, not by a browser session.
    if rest.contains("/callback/") {
        return next.run(request).await;
    }
    let tenant_id = rest.split('/').next().unwrap_or_default();
    if tenant_id.is_empty() {
        return next.run(request).await;
    }
    let Some(pool) = state.identity_pool.as_ref() else {
        return (
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            axum::Json(serde_json::json!({"detail": "The service is temporarily unavailable."})),
        )
            .into_response();
    };
    let user = match crate::context::authenticate(pool, request.headers()).await {
        Ok(user) => user,
        Err(crate::context::AuthError::Unauthenticated(message)) => {
            return (
                axum::http::StatusCode::UNAUTHORIZED,
                axum::Json(serde_json::json!({"detail": message})),
            )
                .into_response()
        }
        Err(crate::context::AuthError::Unavailable(message)) => {
            tracing::error!(%message, "tenant guard could not resolve the session");
            return (
                axum::http::StatusCode::SERVICE_UNAVAILABLE,
                axum::Json(
                    serde_json::json!({"detail": "The service is temporarily unavailable."}),
                ),
            )
                .into_response();
        }
    };
    if user.is_staff {
        return next.run(request).await;
    }
    let member = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM core_tenantmembership \
         WHERE REPLACE(CAST(tenant_id AS TEXT), '-', '') = REPLACE(?, '-', '') \
         AND user_id = ?",
    )
    .bind(tenant_id)
    .bind(user.id)
    .fetch_one(pool)
    .await;
    match member {
        Ok(count) if count > 0 => next.run(request).await,
        Ok(_) => (
            axum::http::StatusCode::NOT_FOUND,
            axum::Json(serde_json::json!({
                "error": {
                    "code": "TENANT_NOT_FOUND",
                    "message": "Tenant not found.",
                    "details": {}
                }
            })),
        )
            .into_response(),
        Err(error) => {
            tracing::error!(%error, "tenant guard could not read membership");
            (
                axum::http::StatusCode::SERVICE_UNAVAILABLE,
                axum::Json(
                    serde_json::json!({"detail": "The service is temporarily unavailable."}),
                ),
            )
                .into_response()
        }
    }
}

/// Reject a cookie-authenticated state change that did not present the masked
/// CSRF token. Bearer callbacks, agents, runners and webhooks carry no session
/// cookie and stay exempt. The Django-style admin forms submit the token as a
/// hidden field, so their handlers keep verifying it themselves.
async fn csrf_guard(
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    if matches!(
        *request.method(),
        axum::http::Method::GET | axum::http::Method::HEAD | axum::http::Method::OPTIONS
    ) {
        return next.run(request).await;
    }
    if request.uri().path().starts_with("/admin/") {
        return next.run(request).await;
    }
    let session_cookie = request
        .headers()
        .get(axum::http::header::COOKIE)
        .and_then(|value| value.to_str().ok())
        .map(|value| {
            value.split(';').any(|part| {
                part.trim()
                    .split_once('=')
                    .map(|(name, _)| name.trim() == "sessionid")
                    .unwrap_or(false)
            })
        })
        .unwrap_or(false);
    if !session_cookie {
        return next.run(request).await;
    }
    if let Err(response) = crate::auth::enforce_csrf(request.headers()) {
        return *response;
    }
    next.run(request).await
}

pub fn router(state: AppState) -> Router {
    let mut router = Router::new()
        .route("/health/live", get(edge_liveness))
        .route("/health/ready", get(health))
        .route("/admin/", get(crate::admin_ui::dashboard))
        .route("/admin/admin.js", get(crate::admin_ui::admin_script))
        .route(
            "/admin/permissions/",
            get(crate::admin_ui::permissions_page).post(crate::admin_ui::update_permission),
        )
        .route(
            "/admin/{table}/",
            get(crate::admin_ui::list_rows).post(crate::admin_ui::bulk),
        )
        .route("/admin/{table}/export/", get(crate::admin_ui::export_csv))
        .route(
            "/admin/{table}/{id}/",
            get(crate::admin_ui::detail).post(crate::admin_ui::update),
        )
        .route("/api/v1/edge/info", get(info))
        .route(
            "/api/v1/workbench/weather/",
            get(crate::workbench_api::weather),
        )
        .route("/api/v1/workbench/place/", get(crate::workbench_api::place))
        .route(
            "/api/v1/workbench/static-map/",
            get(crate::workbench_api::static_map),
        )
        .route(
            "/api/v1/offline-repo/",
            get(crate::offline_repo_api::get_bundle),
        );
    {
        router = router
            .route("/api/v1/auth/csrf/", get(crate::auth::csrf))
            .route("/api/v1/auth/register/", post(crate::auth::register))
            .route(
                "/api/v1/auth/invitations/accept/",
                post(crate::tenancy::accept_tenant_invitation),
            )
            .route("/api/v1/auth/login/", post(crate::auth::login))
            .route("/api/v1/auth/logout/", post(crate::auth::logout))
            .route("/api/v1/auth/oidc/status/", get(crate::oidc::status))
            .route("/api/v1/auth/oidc/start/", get(crate::oidc::start))
            .route("/api/v1/auth/oidc/callback/", get(crate::oidc::callback))
            .route("/api/v1/auth/me/", get(crate::native::current_user))
            .route(
                "/api/v1/tenants/{tenant_id}/projects/{project_id}/execution-targets/",
                axum::routing::get(crate::chat_api::execution_targets),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/projects/{project_id}/external-agent-tasks/",
                axum::routing::get(crate::external_ai_gateway::list_tasks),
            )
            .route(
                "/api/v1/external-agents/callbacks/{task_id}/{token}/",
                axum::routing::post(crate::external_ai_gateway::callback),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/projects/{project_id}/external-agents/",
                axum::routing::get(crate::external_ai_api::list)
                    .post(crate::external_ai_api::create),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/projects/{project_id}/external-agents/{agent_id}/",
                axum::routing::delete(crate::external_ai_api::delete),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/projects/{project_id}/external-agents/{agent_id}/test/",
                axum::routing::post(crate::external_ai_api::test_connection),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/projects/{project_id}/external-agents/{agent_id}/delegate/",
                axum::routing::post(crate::external_ai_api::delegate_test),
            )
            .route(
                "/api/v1/notifications/inbox/",
                get(crate::inbox_api::list).post(crate::inbox_api::mark_all_read),
            )
            .route(
                "/api/v1/notifications/inbox/{id}/read/",
                post(crate::inbox_api::mark_read),
            )
            .route("/api/v1/platform/roadmap/", get(crate::platform_api::roadmap))
            .route(
                "/api/v1/agent-runtime/heartbeat/",
                axum::routing::post(crate::agent_runtime_api::heartbeat),
            )
            .route(
                "/api/v1/agent-runtime/commands/{command_id}/lease/renew/",
                axum::routing::post(crate::agent_runtime_api::renew_lease),
            )
            .route(
                "/api/v1/agent-runtime/telemetry/",
                axum::routing::post(crate::agent_runtime_api::submit_telemetry),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/projects/{project_id}/telemetry/",
                get(crate::agent_runtime_api::list_telemetry),
            )
            .route(
                "/api/v1/agent-nodes/{node_id}/client-certificate/",
                axum::routing::put(crate::agent_runtime_api::bound_client_certificate)
                    .delete(crate::agent_runtime_api::bound_client_certificate),
            )
            .route(
                "/api/v1/agent-nodes/{node_id}/revoke/",
                axum::routing::post(crate::agent_runtime_api::revoke_agent_node),
            )
            .route(
                "/api/v1/agent-nodes/{node_id}/credentials/rotate/",
                axum::routing::post(crate::agent_runtime_api::rotate_agent_credential),
            )
            .route(
                "/api/v1/agent-plugins/{plugin_id}/",
                axum::routing::get(crate::plugin_api::plugin_detail)
                    .post(crate::plugin_api::plugin_detail),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/projects/{project_id}/agent-teams/",
                axum::routing::get(crate::agent_team_api::list_teams)
                    .post(crate::agent_team_api::create_team),
            )
            .route(
                "/api/v1/agent-teams/{team_id}/",
                axum::routing::get(crate::agent_team_api::team_detail)
                    .patch(crate::agent_team_api::team_detail),
            )
            .route(
                "/api/v1/agent-teams/{team_id}/publish/",
                axum::routing::post(crate::agent_team_api::publish_team),
            )
            .route(
                "/api/v1/agent-teams/{team_id}/runs/",
                axum::routing::get(crate::agent_team_api::list_team_runs)
                    .post(crate::agent_team_api::create_team_run),
            )
            .route(
                "/api/v1/agent-team-runs/{run_id}/",
                axum::routing::get(crate::agent_team_api::team_run_detail),
            )
            .route(
                "/api/v1/cluster-deployments/{deployment_id}/bmh-inventory/sync/",
                axum::routing::post(crate::cluster_sync_api::sync_bmh_inventory),
            )
            .route(
                "/api/v1/cluster-deployments/{deployment_id}/preflight/eph/sync/",
                axum::routing::post(crate::cluster_sync_api::sync_eph_preflight),
            )
            .route(
                "/api/v1/cluster-deployments/{deployment_id}/etcd-backup/",
                axum::routing::get(crate::etcd_api::get_state),
            )
            .route(
                "/api/v1/cluster-deployments/{deployment_id}/etcd-backup/policy/",
                axum::routing::post(crate::etcd_api::update_policy),
            )
            .route(
                "/api/v1/cluster-deployments/{deployment_id}/etcd-backup/run/",
                axum::routing::post(crate::etcd_api::run_backup),
            )
            .route(
                "/api/v1/cluster-deployments/{deployment_id}/etcd-backup/check/",
                axum::routing::post(crate::etcd_api::run_check),
            )
            .route(
                "/api/v1/cluster-deployments/{deployment_id}/network/evidence/verify/",
                axum::routing::post(crate::cluster_api::verify_network_evidence),
            )
            .route(
                "/api/v1/cluster-deployments/{deployment_id}/progress/",
                axum::routing::get(crate::cluster_api::get_deployment_progress),
            )
            .route(
                "/api/v1/cluster-deployments/{deployment_id}/",
                axum::routing::get(crate::cluster_api::get_deployment),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/projects/{project_id}/infrastructure-networks/",
                axum::routing::any(crate::infra_api::profile),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/projects/{project_id}/infrastructure-networks/lld/",
                axum::routing::post(crate::infra_api::lld_import)
                    .layer(axum::extract::DefaultBodyLimit::max(8 * 1024 * 1024)),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/projects/{project_id}/registry/images/",
                axum::routing::get(crate::registry_api::list_images)
                    .post(crate::registry_api::create_image),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/projects/{project_id}/registry/summary/",
                axum::routing::get(crate::registry_api::summary),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/projects/{project_id}/registry/pull-plan/",
                axum::routing::get(crate::registry_api::pull_plan),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/projects/{project_id}/registry/images/{image_id}/",
                axum::routing::get(crate::registry_api::image),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/projects/{project_id}/registry/images/{image_id}/scan/",
                axum::routing::post(crate::registry_api::scan),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/projects/{project_id}/registry/images/{image_id}/sign/",
                axum::routing::post(crate::registry_api::sign),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/projects/{project_id}/registry/images/{image_id}/promote/",
                axum::routing::post(crate::registry_api::promote),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/projects/{project_id}/registry/images/{image_id}/events/",
                axum::routing::get(crate::registry_api::events),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/projects/{project_id}/cluster-deployments/defaults/",
                axum::routing::get(crate::cluster_api::deployment_defaults),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/projects/{project_id}/cluster-deployments/ironic-template/",
                axum::routing::post(crate::cluster_sync_api::ironic_template),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/projects/{project_id}/cluster-deployments/",
                axum::routing::get(crate::cluster_api::list_deployments)
                    .post(crate::cluster_create_api::create_deployment),
            )
            .route(
                "/api/v1/metal3/lab-workflow/",
                axum::routing::get(crate::lab_api::lab_workflow),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/agent-plugins/versions/",
                axum::routing::get(crate::plugin_api::list_plugin_versions),
            )
            .route(
                "/api/v1/agent-plugins/{plugin_id}/activate/",
                axum::routing::post(crate::plugin_api::activate_plugin_version),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/projects/{project_id}/fleet/machines/",
                axum::routing::get(crate::agent_runtime_api::fleet_machines),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/projects/{project_id}/archive-items/",
                axum::routing::get(crate::archive_api::list_archive_items),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/projects/{project_id}/archive-items/{item_type}/{item_id}/restore/",
                axum::routing::post(crate::archive_api::restore_archive_item),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/projects/{project_id}/archive-items/{item_type}/{item_id}/",
                axum::routing::delete(crate::archive_api::purge_archive_item),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/projects/{project_id}/marketplace-agents/",
                axum::routing::get(crate::plugin_api::list_marketplace_agents),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/projects/{project_id}/agent-plugins/{plugin_id}/capabilities/{capability}/invoke/",
                axum::routing::post(crate::plugin_api::invoke_project_capability),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/projects/{project_id}/agent-capabilities/",
                axum::routing::get(crate::plugin_api::list_capabilities),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/projects/{project_id}/mcp-tools/",
                axum::routing::get(crate::mcp_api::list_tool_inventory),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/projects/{project_id}/mcp/",
                axum::routing::post(crate::mcp_api::serve),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/projects/{project_id}/events/stream/",
                axum::routing::get(crate::realtime_api::events_stream),
            )
            .route(
                "/ws/tenants/{tenant_id}/projects/{project_id}/events/",
                axum::routing::get(crate::realtime_api::events_socket),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/projects/{project_id}/fleet/network/collect/",
                axum::routing::post(crate::agent_runtime_api::collect_fleet_network),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/projects/{project_id}/agent-commands/",
                axum::routing::get(crate::agent_runtime_api::list_project_commands),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/projects/{project_id}/network-fabric/deployments/{deployment_id}/",
                axum::routing::get(crate::network_fabric_api::deployment_status),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/projects/{project_id}/network-fabric/switch-credentials/",
                axum::routing::post(crate::network_fabric_api::create_switch_credential),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/projects/{project_id}/os-images/",
                axum::routing::get(crate::agent_runtime_api::list_project_os_images),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/privacy/deletion-requests/",
                axum::routing::get(crate::privacy_api::deletion_requests)
                    .post(crate::privacy_api::deletion_requests),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/privacy/grants/",
                axum::routing::get(crate::privacy_api::list_grants),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/privacy/grants/{grant_id}/",
                axum::routing::delete(crate::privacy_api::revoke_grant),
            )
            // Node-files are OS packages baked into the node image. The API
            // only lists reviewed digests for dispatch: no browser upload,
            // delete, build lock or archive download endpoint exists.
            .route(
                "/api/v1/tenants/{tenant_id}/projects/{project_id}/node-bundles/",
                axum::routing::get(crate::node_bundle_api::list),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/projects/{project_id}/node-bundles/register/",
                axum::routing::post(crate::node_bundle_api::register),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/projects/{project_id}/agent-nodes/",
                axum::routing::get(crate::agent_runtime_api::list_agent_nodes)
                    .post(crate::agent_runtime_api::create_agent_node),
            )
            .route(
                "/api/v1/agent-nodes/{node_id}/commands/",
                axum::routing::get(crate::agent_runtime_api::list_node_commands)
                    .post(crate::agent_runtime_api::create_node_command),
            )
            .route(
                "/api/v1/agent-commands/{command_id}/approve/",
                axum::routing::post(crate::agent_runtime_api::approve_command),
            )
            .route(
                "/api/v1/agent-commands/{command_id}/cancel/",
                axum::routing::post(crate::agent_runtime_api::cancel_command),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/projects/{project_id}/fleet/machines/discovery/",
                axum::routing::post(crate::fleet_boot::discovery),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/projects/{project_id}/fleet/machines/pxe-boot/",
                axum::routing::post(crate::fleet_boot::pxe_boot),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/projects/{project_id}/fleet/machines/{machine_id}/power/",
                axum::routing::get(crate::fleet_boot::power_state)
                    .post(crate::fleet_boot::power),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/projects/{project_id}/fleet/machines/bmh-inventory/",
                axum::routing::post(crate::fleet_api::bmh_inventory),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/projects/{project_id}/fleet/machines/{machine_id}/bmc-config/",
                axum::routing::put(crate::fleet_machine_api::update_bmc_config)
                    .post(crate::fleet_machine_api::verify_bmc),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/projects/{project_id}/fleet/machines/{machine_id}/network/verify/",
                axum::routing::get(crate::fleet_machine_api::verify_networks),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/projects/{project_id}/fleet/machines/{machine_id}/firmware/",
                axum::routing::get(crate::fleet_machine_api::list_firmware),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/projects/{project_id}/fleet/machines/{machine_id}/firmware/upgrades/",
                axum::routing::post(crate::fleet_machine_api::request_firmware_upgrade),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/projects/{project_id}/fleet/machines/{machine_id}/firmware/upgrades/{job_id}/",
                axum::routing::get(crate::fleet_machine_api::firmware_upgrade_detail),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/projects/{project_id}/fleet/machines/{machine_id}/lifecycle-review/",
                axum::routing::post(crate::fleet_machine_api::lifecycle_review),
            )
            .route(
                "/api/v1/agent-runtime/inventory/",
                axum::routing::post(crate::agent_runtime_api::report_inventory),
            )
            .route(
                "/api/v1/agent-runtime/commands/poll/",
                axum::routing::post(crate::agent_runtime_api::poll_commands),
            )
            .route(
                "/api/v1/agent-runtime/commands/{command_id}/result/",
                axum::routing::post(crate::agent_runtime_api::command_result),
            )
            .route(
                "/api/v1/tenants/",
                get(crate::tenancy::list_tenants).post(crate::tenancy::create_tenant),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/projects/",
                get(crate::tenancy::list_projects).post(crate::tenancy::create_project),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/members/",
                get(crate::tenancy::list_tenant_members).post(crate::tenancy::create_tenant_member),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/invitations/",
                get(crate::tenancy::list_tenant_invitations)
                    .post(crate::tenancy::create_tenant_invitation),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/invitations/{invitation_id}/",
                axum::routing::delete(crate::tenancy::revoke_tenant_invitation),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/service-identities/",
                get(crate::tenancy::list_service_identities)
                    .post(crate::tenancy::create_service_identity),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/service-identities/{identity_id}/",
                axum::routing::patch(crate::tenancy::update_service_identity)
                    .delete(crate::tenancy::revoke_service_identity),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/service-identities/{identity_id}/rotate/",
                axum::routing::post(crate::tenancy::rotate_service_identity),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/members/{membership_id}/",
                patch(crate::tenancy::update_tenant_member)
                    .delete(crate::tenancy::delete_tenant_member),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/projects/{project_id}/members/",
                get(crate::tenancy::list_project_members)
                    .post(crate::tenancy::create_project_member),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/projects/{project_id}/members/{membership_id}/",
                patch(crate::tenancy::update_project_member)
                    .delete(crate::tenancy::delete_project_member),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/projects/{project_id}/tasks/",
                get(crate::tasks::list_tasks).post(crate::tasks::create_task),
            )
            .route("/api/v1/tasks/{task_id}/", get(crate::tasks::get_task))
            .route(
                "/api/v1/tasks/{task_id}/cancel/",
                post(crate::tasks::cancel_task),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/audit-events/",
                get(crate::audit_api::list_tenant_events),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/audit-events/export/",
                get(crate::audit_api::export_tenant_events),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/audit-events/verify/",
                get(crate::audit_api::verify_tenant_events),
            )
            .route(
                "/api/v1/audit-events/global/",
                get(crate::audit_api::list_global_events),
            )
            .route(
                "/api/v1/audit-events/global/export/",
                get(crate::audit_api::export_global_events),
            )
            .route(
                "/api/v1/audit-events/global/verify/",
                get(crate::audit_api::verify_global_events),
            )
            .route(
                "/api/v1/system/overview/",
                get(crate::system_api::overview),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/capability-policy/",
                get(crate::capability_policy::get_capability_policy)
                    .put(crate::capability_policy::put_capability_policy),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/capability-approvals/",
                get(crate::capability_approval::list_approvals),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/capability-approvals/{approval_id}/approve/",
                post(crate::capability_approval::approve),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/capability-approvals/{approval_id}/reject/",
                post(crate::capability_approval::reject),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/token-budget/",
                get(crate::token_budget::get_budget)
                    .put(crate::token_budget::update_budget)
                    .patch(crate::token_budget::patch_budget),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/projects/{project_id}/workflows/",
                get(crate::workflows::list_workflows).post(crate::workflows::create_workflow),
            )
            .route(
                "/api/v1/workflows/{workflow_id}/",
                get(crate::workflows::get_workflow).patch(crate::workflows::update_workflow),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/projects/{project_id}/workflow-catalog/",
                get(crate::workflow_reads::catalog),
            )
            .route(
                "/api/v1/workflows/{workflow_id}/validate/",
                post(crate::workflows::validate_workflow),
            )
            .route(
                "/api/v1/workflows/{workflow_id}/publish/",
                post(crate::workflows::publish_workflow),
            )
            .route(
                "/api/v1/workflows/{workflow_id}/runs/",
                get(crate::workflow_reads::list_runs).post(crate::workflow_reads::create_run),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/projects/{project_id}/workflows/{workflow_id}/webhooks/",
                get(crate::workflow_webhooks::list_webhooks)
                    .post(crate::workflow_webhooks::create_webhook),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/projects/{project_id}/workflows/{workflow_id}/schedules/",
                get(crate::workflow_schedules::list_schedules)
                    .post(crate::workflow_schedules::create_schedule),
            )
            .route(
                "/api/v1/workflow-schedules/{schedule_id}/",
                axum::routing::delete(crate::workflow_schedules::delete_schedule),
            )
            .route(
                "/api/v1/workflow-webhooks/{webhook_id}/",
                axum::routing::delete(crate::workflow_webhooks::revoke_webhook),
            )
            .route(
                "/api/v1/workflow-hooks/{token}/",
                post(crate::workflow_webhooks::trigger_webhook),
            )
            .route(
                "/api/v1/workflow-runs/{run_id}/",
                get(crate::workflow_steps::get_run),
            )
            .route(
                "/api/v1/workflow-runs/{run_id}/logs/",
                get(crate::workflow_logs::list_logs),
            )
            .route(
                "/api/v1/workflow-runs/{run_id}/steps/{node_id}/approve/",
                post(crate::workflow_steps::approve),
            )
            .route(
                "/api/v1/workflow-runs/{run_id}/steps/{node_id}/reject/",
                post(crate::workflow_steps::reject),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/plugins/openapi-import/",
                post(crate::openapi_import::import_openapi),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/model-providers/",
                get(crate::model_api::list_providers).post(crate::model_api::create_provider),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/model-providers/catalog/",
                get(crate::model_api::provider_catalog),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/model-providers/{provider_id}/account/",
                get(crate::model_api::get_provider_account)
                    .post(crate::model_api::link_provider_account)
                    .delete(crate::model_api::delete_provider_account),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/model-providers/oauth/{preset_key}/start/",
                post(crate::model_api::oauth_start),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/model-providers/oauth/{preset_key}/exchange/",
                post(crate::model_api::oauth_exchange),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/model-providers/{provider_id}/models/",
                get(crate::model_api::list_configs).post(crate::model_api::create_config),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/model-configs/{model_config_id}/",
                axum::routing::patch(crate::model_api::update_config),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/model-configs/{model_config_id}/test/",
                axum::routing::post(crate::chat_api::test_model),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/projects/{project_id}/agents/",
                get(crate::agent_api::list_agents).post(crate::agent_api::create_agent),
            )
            .route(
                "/api/v1/agents/{agent_id}/",
                get(crate::agent_api::get_agent).patch(crate::agent_api::update_agent),
            )
            .route(
                "/api/v1/agents/{agent_id}/publish/",
                post(crate::agent_api::publish_agent),
            )
            .route(
                "/api/v1/agents/{agent_id}/runs/",
                get(crate::agent_api::list_agent_runs).post(crate::agent_api::create_agent_run),
            )
            .route(
                "/api/v1/runs/{run_id}/",
                get(crate::agent_api::get_agent_run),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/billing/plans/",
                get(crate::billing_api::list_plans),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/billing/subscription/",
                get(crate::billing_api::get_subscription),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/billing/usage/",
                get(crate::billing_api::get_usage),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/billing/capabilities/",
                get(crate::billing_api::get_capabilities),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/billing/orders/",
                get(crate::billing_api::list_orders).post(crate::billing_api::create_order),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/billing/orders/{order_id}/",
                get(crate::billing_api::get_order),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/billing/orders/{order_id}/status/",
                get(crate::billing_api::get_order_status),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/billing/orders/{order_id}/invoice/",
                get(crate::billing_api::get_invoice),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/billing/orders/{order_id}/invoice.html",
                get(crate::billing_api::get_invoice_html),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/billing/orders/{order_id}/invoice.pdf",
                get(crate::billing_api::get_invoice_pdf),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/billing/orders/{order_id}/close/",
                axum::routing::post(crate::billing_api::close_order),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/billing/orders/{order_id}/refund/",
                axum::routing::post(crate::billing_ext_api::refund_order),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/billing/reconciliation/",
                get(crate::billing_ext_api::reconciliation),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/billing/payments/{channel}/callback/",
                axum::routing::post(crate::billing_ext_api::payment_callback),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/agent-plugins/studio/discover/",
                axum::routing::post(crate::plugin_studio_api::studio_discover),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/agent-plugins/studio/test/",
                axum::routing::post(crate::plugin_studio_api::studio_test),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/agent-plugins/studio/publish/",
                axum::routing::post(crate::plugin_studio_api::studio_publish),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/agent-plugins/{plugin_id}/discover/",
                axum::routing::post(crate::plugin_studio_api::discover_published_plugin),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/projects/{project_id}/plugin-oauth/",
                axum::routing::get(crate::plugin_oauth_api::list_connections),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/projects/{project_id}/plugin-oauth/{installation_id}/refresh/",
                axum::routing::post(crate::plugin_oauth_api::refresh_connection),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/projects/{project_id}/plugin-oauth/{installation_id}/disconnect/",
                axum::routing::post(crate::plugin_oauth_api::disconnect_connection),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/agent-plugins/studio/oauth/authorize/",
                axum::routing::post(crate::plugin_studio_api::oauth_authorize),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/agent-plugins/studio/oauth/callback/",
                get(crate::plugin_studio_api::oauth_callback_get)
                    .post(crate::plugin_studio_api::oauth_callback_post),
            )
            .route(
                "/api/v1/users/me/",
                get(crate::account_api::get_profile).patch(crate::account_api::update_profile),
            )
            .route(
                "/api/v1/users/me/identities/",
                get(crate::account_api::list_identities),
            )
            .route(
                "/api/v1/users/me/password/",
                axum::routing::post(crate::account_api::change_password),
            )
            .route(
                "/api/v1/users/me/sessions/revoke-all/",
                axum::routing::post(crate::account_api::revoke_all_other_sessions),
            )
            .route(
                "/api/v1/admin/users/{user_id}/sessions/revoke/",
                axum::routing::post(crate::account_api::admin_revoke_user_sessions),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/privacy/sessions/",
                get(crate::account_api::list_privacy_sessions),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/privacy/sessions/{session_key}/revoke/",
                axum::routing::post(crate::account_api::revoke_privacy_session),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/settings/{section}/",
                get(crate::settings_api::tenant_get).patch(crate::settings_api::tenant_patch),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/projects/{project_id}/scheduled-jobs/",
                get(crate::scheduled_api::list_jobs).post(crate::scheduled_api::create_job),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/projects/{project_id}/scheduled-jobs/{job_id}/",
                get(crate::scheduled_api::get_job)
                    .patch(crate::scheduled_api::update_job)
                    .delete(crate::scheduled_api::delete_job),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/projects/{project_id}/scheduled-jobs/{job_id}/run-now/",
                axum::routing::post(crate::scheduled_api::run_job_now),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/projects/{project_id}/settings/{section}/",
                get(crate::settings_api::project_get).patch(crate::settings_api::project_patch),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/settings/notifications/endpoints/",
                get(crate::notification_api::list_endpoints)
                    .post(crate::notification_api::create_endpoint),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/settings/notifications/endpoints/{endpoint_id}/",
                axum::routing::patch(crate::notification_api::update_endpoint)
                    .delete(crate::notification_api::delete_endpoint),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/settings/notifications/endpoints/{endpoint_id}/test/",
                axum::routing::post(crate::notification_api::test_endpoint),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/feedback/",
                get(crate::preferences_api::list_feedback)
                    .post(crate::preferences_api::create_feedback),
            )
            .route(
                "/api/v1/meta/shortcuts/",
                get(crate::preferences_api::shortcuts),
            )
            .route("/api/v1/meta/about/", get(crate::preferences_api::about))
            .route(
                "/api/v1/users/me/preferences/{namespace}/",
                get(crate::preferences_api::get_preferences)
                    .put(crate::preferences_api::update_preferences)
                    .patch(crate::preferences_api::update_preferences),
            )
            .route(
                "/api/v1/users/me/sessions/",
                get(crate::account_api::list_sessions),
            )
            .route(
                "/api/v1/users/me/sessions/{session_key}/revoke/",
                axum::routing::post(crate::account_api::revoke_session),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/billing/subscription/change/",
                axum::routing::post(crate::billing_api::change_subscription),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/billing/subscription/trial/",
                axum::routing::post(crate::billing_api::start_subscription_trial),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/billing/subscription/cancel/",
                axum::routing::post(crate::billing_api::cancel_subscription),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/billing/subscription/resume/",
                axum::routing::post(crate::billing_api::resume_subscription),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/billing/subscription/renew/",
                axum::routing::post(crate::billing_api::renew_subscription),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/billing/subscription/settle/",
                axum::routing::post(crate::billing_api::settle_subscriptions),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/billing/tax-profile/",
                get(crate::billing_lifecycle::get_tax_profile)
                    .put(crate::billing_lifecycle::put_tax_profile),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/billing/subscription/auto-renew/",
                axum::routing::post(crate::billing_lifecycle::put_auto_renew),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/billing/dunning/",
                get(crate::billing_lifecycle::get_dunning),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/billing/tax-summary/",
                get(crate::billing_lifecycle::get_tax_summary),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/billing/payments/credentials/{channel}/",
                get(crate::billing_api::get_payment_credentials)
                    .put(crate::billing_api::put_payment_credentials),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/billing/payments/credentials/{channel}/verify/",
                axum::routing::post(crate::billing_api::verify_payment_credentials),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/projects/{project_id}/agent-chat/threads/",
                get(crate::chat_api::list_threads).post(crate::chat_api::create_thread),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/projects/{project_id}/agent-chat/context/",
                get(crate::chat_api::chat_context),
            )
            .route(
                "/api/v1/agent-chat/threads/{thread_id}/messages/",
                get(crate::chat_api::list_messages).post(crate::chat_api::create_message),
            )
            .route(
                "/api/v1/agent-chat/threads/{thread_id}/attachments/",
                get(crate::chat_api::list_attachments).post(crate::chat_api::upload_attachment),
            )
            .route(
                "/api/v1/agent-chat/attachments/{attachment_id}/",
                get(crate::chat_api::download_attachment)
                    .delete(crate::chat_api::delete_attachment),
            )
            .route(
                "/api/v1/agent-chat/threads/{thread_id}/",
                get(crate::chat_api::get_thread)
                    .patch(crate::chat_api::update_thread)
                    .delete(crate::chat_api::delete_thread),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/marketplace/catalog/",
                get(crate::plugin_api::marketplace_catalog),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/marketplace/catalog/{plugin_key}/",
                get(crate::plugin_api::marketplace_catalog_detail),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/agent-plugins/",
                get(crate::plugin_api::list_plugins)
                    .post(crate::plugin_api::create_plugin),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/projects/{project_id}/agent-plugin-installations/",
                get(crate::plugin_api::list_installations)
                    .post(crate::plugin_api::create_installation),
            )
            .route(
                "/api/v1/agent-plugin-installations/{installation_id}/status/",
                post(crate::plugin_api::update_installation_status),
            )
            .route(
                "/api/v1/agent-plugin-installations/{installation_id}/credential/",
                post(crate::plugin_api::rotate_installation_credential),
            )
            .route(
                "/api/v1/agent-plugin-installations/{installation_id}/bind-agent/",
                post(crate::plugin_api::bind_installation_agents),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/data-controls/exports/",
                axum::routing::get(crate::data_export_api::list_or_create)
                    .post(crate::data_export_api::list_or_create),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/data-controls/exports/{job_id}/",
                axum::routing::get(crate::data_export_api::detail),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/data-controls/exports/{job_id}/download/",
                axum::routing::get(crate::data_export_api::download),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/data-controls/exports/{job_id}/expire/",
                axum::routing::post(crate::data_export_api::expire),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/projects/{project_id}/workload-pools/",
                axum::routing::get(crate::workload_pool_api::list_pools)
                    .post(crate::workload_pool_api::create_pool),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/projects/{project_id}/workload-pools/{pool_id}/",
                axum::routing::put(crate::workload_pool_api::update_pool)
                    .delete(crate::workload_pool_api::delete_pool),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/projects/{project_id}/knowledge-search/",
                axum::routing::post(crate::knowledge_api::search_documents),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/projects/{project_id}/knowledge-vault/",
                get(crate::knowledge_api::vault_overview)
                    .post(crate::knowledge_api::create_vault_note),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/projects/{project_id}/knowledge-bases/",
                get(crate::knowledge_api::list_knowledge_bases)
                    .post(crate::knowledge_api::create_knowledge_base),
            )
            .route(
                "/api/v1/knowledge-bases/{knowledge_base_id}/documents/",
                get(crate::knowledge_api::list_documents)
                    .post(crate::knowledge_api::create_document),
            )
            .route(
                "/api/v1/knowledge-bases/{knowledge_base_id}/upload/",
                axum::routing::post(crate::knowledge_api::upload_document).layer(
                    axum::extract::DefaultBodyLimit::max(
                        crate::knowledge_files::MAX_FILE_BYTES + 1024 * 1024,
                    ),
                ),
            )
            .route(
                "/api/v1/knowledge-documents/{document_id}/",
                axum::routing::delete(crate::knowledge_api::delete_document),
            )
            .route(
                "/api/v1/knowledge-documents/{document_id}/retry/",
                axum::routing::post(crate::knowledge_api::retry_document),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/projects/{project_id}/coding/repositories/",
                get(crate::coding_api::list_repositories)
                    .post(crate::coding_api::create_repository),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/projects/{project_id}/coding/repositories/{repository_id}/rotate-token/",
                axum::routing::post(crate::coding_api::rotate_repository_token),
            )
            .route(
                "/api/v1/tenants/{tenant_id}/projects/{project_id}/coding/runs/",
                get(crate::coding_api::list_runs).post(crate::coding_api::create_run),
            )
            .route(
                "/api/v1/coding/runs/{run_id}/",
                get(crate::coding_api::get_run),
            )
            .route(
                "/api/v1/coding/runs/{run_id}/cancel/",
                axum::routing::post(crate::coding_api::cancel_run),
            )
            .route(
                "/api/v1/coding/runs/{run_id}/events/",
                get(crate::coding_api::list_events).post(crate::coding_api::append_event),
            )
            .route(
                "/api/v1/coding/runs/{run_id}/complete/",
                axum::routing::post(crate::coding_api::complete_run),
            )
            .route(
                "/api/v1/coding/runs/{run_id}/review/",
                axum::routing::post(crate::coding_api::review_run),
            )
            .route(
                "/api/v1/coding/runs/{run_id}/retry/",
                axum::routing::post(crate::coding_api::retry_run),
            )
            .route(
                "/api/v1/coding/runner/claim/",
                axum::routing::post(crate::coding_api::claim_run),
            )
            .route("/api/v1/", get(api_root));
    }
    let router = router
        .route("/metrics", get(crate::metrics::scrape))
        .layer(axum::middleware::from_fn(crate::metrics::track))
        .layer(axum::middleware::from_fn(peer_address_layer))
        .fallback(spa_fallback)
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            tenant_membership_guard,
        ))
        .layer(axum::middleware::from_fn(csrf_guard))
        .layer(axum::middleware::from_fn(security_headers))
        .with_state(state);
    // Route matching runs before ordinary router layers, so a tunnelled
    // PUT/PATCH/DELETE has to be rewritten around the whole router instead of
    // inside it. Without this, every write the studio tunnels through POST
    // answers 405 and no settings or resource edit can be saved.
    Router::new()
        .fallback_service(tower::util::MapRequestLayer::new(apply_method_override).layer(router))
}

/// Browsers get a restrictive baseline on every response: no MIME sniffing,
/// no framing, no referrer leakage, and a self-only script policy. Inline
/// styles stay allowed because Element Plus sets component styles at runtime.
async fn security_headers(
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let private = {
        let path = request.uri().path();
        path.starts_with("/api/") || path.starts_with("/admin/")
    };
    let secure = request.uri().scheme_str() == Some("https")
        || request
            .headers()
            .get("x-forwarded-proto")
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.eq_ignore_ascii_case("https"));
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    headers.insert(
        axum::http::header::X_CONTENT_TYPE_OPTIONS,
        axum::http::HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        axum::http::header::X_FRAME_OPTIONS,
        axum::http::HeaderValue::from_static("DENY"),
    );
    headers.insert(
        axum::http::header::REFERRER_POLICY,
        axum::http::HeaderValue::from_static("same-origin"),
    );
    headers.insert(
        axum::http::HeaderName::from_static("permissions-policy"),
        axum::http::HeaderValue::from_static(
            "camera=(), microphone=(), geolocation=(), payment=()",
        ),
    );
    headers.insert(
        axum::http::HeaderName::from_static("cross-origin-opener-policy"),
        axum::http::HeaderValue::from_static("same-origin-allow-popups"),
    );
    if secure {
        headers.insert(
            axum::http::header::STRICT_TRANSPORT_SECURITY,
            axum::http::HeaderValue::from_static("max-age=31536000; includeSubDomains"),
        );
    }
    if private {
        headers.insert(
            axum::http::header::CACHE_CONTROL,
            axum::http::HeaderValue::from_static("no-store"),
        );
        headers.insert(
            axum::http::HeaderName::from_static("pragma"),
            axum::http::HeaderValue::from_static("no-cache"),
        );
    }
    headers.insert(
        axum::http::HeaderName::from_static("content-security-policy"),
        axum::http::HeaderValue::from_static(
            "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob: https:; font-src 'self' data:; connect-src 'self' https: wss:; frame-ancestors 'none'; base-uri 'self'; form-action 'self'",
        ),
    );
    response
}

/// Proxies in front of this origin may reject PUT/PATCH/DELETE outright, so the
/// studio sends them as POST with `X-HTTP-Method-Override`. Only the three
/// tunneled verbs are accepted; anything else keeps the method it arrived with.
fn apply_method_override<B>(mut request: axum::http::Request<B>) -> axum::http::Request<B> {
    let override_name = request
        .headers()
        .get("x-http-method-override")
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    if let Some(name) = override_name {
        if let Ok(method) =
            axum::http::Method::from_bytes(name.trim().to_ascii_uppercase().as_bytes())
        {
            if matches!(
                method,
                axum::http::Method::PUT | axum::http::Method::PATCH | axum::http::Method::DELETE
            ) {
                *request.method_mut() = method;
            }
        }
    }
    request
}

async fn api_root() -> Json<Value> {
    Json(json!({
        "name": "AI Agent Stack API",
        "version": option_env!("AI_AGENT_STACK_VERSION").unwrap_or(env!("CARGO_PKG_VERSION")),
    }))
}

/// Unknown paths are served from the built web studio when `RUST_API_STATIC_DIR`
/// is configured; otherwise they stay API-shaped 404 JSON.
async fn spa_fallback(state: State<AppState>, uri: axum::http::Uri) -> Response {
    match state.config.static_dir.as_deref() {
        Some(root) => crate::static_assets::serve(root, &uri).await,
        None => not_found().await,
    }
}

async fn not_found() -> Response {
    (
        StatusCode::NOT_FOUND,
        Json(json!({
            "error": {
                "code": "ROUTE_NOT_IMPLEMENTED",
                "message": "This endpoint is not implemented by the Rust API.",
            }
        })),
    )
        .into_response()
}

async fn edge_liveness() -> Response {
    Json(json!({
        "status": "ok",
        "service": "rust-api",
        "native_identity": true,
    }))
    .into_response()
}

/// Readiness that reflects the actual database instead of a constant.
///
/// The studio shows the engine name next to its status, so the probe answers
/// with the dialect it is really talking to (preview runs on SQLite, production
/// on PostgreSQL) and fails with 503 when the pool cannot answer.
async fn health(State(state): State<AppState>) -> Response {
    let dialect = state
        .config
        .database_url
        .as_deref()
        .map(crate::tenancy::dialect_name)
        .unwrap_or("none");
    let database = match state.identity_pool.as_ref() {
        Some(pool) => sqlx::query("SELECT 1").fetch_optional(pool).await.is_ok(),
        None => false,
    };
    let status = if database { "ready" } else { "degraded" };
    let code = if database {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    (
        code,
        Json(json!({
            "status": status,
            "service": "rust-api",
            "database": if database { "ok" } else { "unavailable" },
            "database_dialect": dialect,
        })),
    )
        .into_response()
}

#[derive(serde::Serialize)]
struct ApiInfo {
    service: &'static str,
    version: &'static str,
    websocket: bool,
    server_sent_events: bool,
}

async fn info() -> Json<ApiInfo> {
    Json(ApiInfo {
        service: "rust-api",
        version: env!("CARGO_PKG_VERSION"),
        websocket: true,
        server_sent_events: true,
    })
}

#[cfg(test)]
mod sqlite_boot_tests {
    use super::{prepare_sqlite_database, sqlite_pool_options};

    #[tokio::test]
    async fn connections_wait_for_the_write_lock_instead_of_failing() {
        let dir = std::env::temp_dir().join(format!("sqlite-pragmas-{}", uuid::Uuid::new_v4()));
        let path = dir.join("pool.db");
        let url = format!("sqlite://{}", path.display());
        prepare_sqlite_database(&url).unwrap();
        sqlx::any::install_default_drivers();
        let pool = sqlite_pool_options()
            .max_connections(1)
            .connect(&url)
            .await
            .expect("pool connects");
        let row = sqlx::query("PRAGMA busy_timeout")
            .fetch_one(&pool)
            .await
            .expect("busy_timeout readable");
        let timeout: i64 = sqlx::Row::get(&row, 0);
        assert_eq!(timeout, 5000);
        let row = sqlx::query("PRAGMA journal_mode")
            .fetch_one(&pool)
            .await
            .expect("journal mode readable");
        let mode: String = sqlx::Row::get(&row, 0);
        assert_eq!(mode.to_lowercase(), "wal");
        pool.close().await;
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn browser_responses_carry_security_headers() {
        use tower::ServiceExt;
        let app = axum::Router::new()
            .route("/", axum::routing::get(|| async { "ok" }))
            .route("/api/v1/probe", axum::routing::get(|| async { "ok" }))
            .layer(axum::middleware::from_fn(super::security_headers));
        let response = app
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .uri("/")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.headers()["x-content-type-options"], "nosniff");
        assert_eq!(response.headers()["x-frame-options"], "DENY");
        assert_eq!(response.headers()["referrer-policy"], "same-origin");
        assert!(response.headers()["content-security-policy"]
            .to_str()
            .unwrap()
            .contains("script-src 'self'"));
        let response = app
            .oneshot(
                axum::http::Request::builder()
                    .uri("/api/v1/probe")
                    .header("x-forwarded-proto", "https")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.headers()["cache-control"], "no-store");
        assert!(response.headers()["strict-transport-security"]
            .to_str()
            .unwrap()
            .contains("max-age=31536000"));
        assert_eq!(response.headers()["pragma"], "no-cache");
    }

    #[test]
    fn creates_the_file_and_its_directory() {
        let dir = std::env::temp_dir().join(format!("sqlite-boot-{}", uuid::Uuid::new_v4()));
        let path = dir.join("nested").join("preview.db");
        let url = format!("sqlite://{}", path.display());
        prepare_sqlite_database(&url).unwrap();
        assert!(path.exists());
        prepare_sqlite_database(&url).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn ignores_other_engines_and_memory() {
        prepare_sqlite_database("postgres://u@h/db").unwrap();
        prepare_sqlite_database("sqlite://").unwrap();
        prepare_sqlite_database("sqlite://:memory:").unwrap();
        prepare_sqlite_database("sqlite::memory:").unwrap();
    }

    #[test]
    fn strips_query_parameters() {
        let dir = std::env::temp_dir().join(format!("sqlite-boot-q-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("db.sqlite");
        let url = format!("sqlite://{}?mode=rwc", path.display());
        prepare_sqlite_database(&url).unwrap();
        assert!(path.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

#[cfg(test)]
mod connector_rate_tests {
    use super::*;

    #[test]
    fn connector_rate_window_rejects_after_the_limit_and_recovers() {
        let mut calls = HashMap::new();
        let start = Instant::now();
        assert!(check_connector_rate(&mut calls, "t1", 2, start).is_ok());
        assert!(check_connector_rate(&mut calls, "t1", 2, start).is_ok());
        let retry = check_connector_rate(&mut calls, "t1", 2, start).unwrap_err();
        assert!((59..=60).contains(&retry));
        assert!(check_connector_rate(&mut calls, "t2", 2, start).is_ok());
        let later = start + CONNECTOR_WINDOW + Duration::from_secs(1);
        assert!(check_connector_rate(&mut calls, "t1", 2, later).is_ok());
    }

    #[test]
    fn disabled_or_empty_rate_limits_never_block() {
        let mut calls = HashMap::new();
        let now = Instant::now();
        assert!(check_connector_rate(&mut calls, "t1", 0, now).is_ok());
        assert!(check_connector_rate(&mut calls, "t1", 0, now).is_ok());
        assert!(check_connector_rate(&mut calls, "", 1, now).is_ok());
    }
}
