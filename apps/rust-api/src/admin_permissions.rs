//! Rust-native admin permissions.
//!
//! Django's `auth_permission` rows cannot be reused because fresh databases no
//! longer install the retired ORM schema. Grants live in `rust_admin_grant`
//! instead: a staff user with no rows keeps full access for compatibility, and
//! the first row switches the account to explicit per-table permissions.

use serde::Deserialize;
use sqlx::AnyPool;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    View,
    Change,
    Delete,
}

impl Action {
    fn as_str(self) -> &'static str {
        match self {
            Action::View => "view",
            Action::Change => "change",
            Action::Delete => "delete",
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct Grant {
    pub user_id: i64,
    pub table_name: String,
    pub can_view: i64,
    pub can_change: i64,
    pub can_delete: i64,
}

impl Grant {
    fn permits(&self, table: &str, action: Action) -> bool {
        if self.table_name != "*" && self.table_name != table {
            return false;
        }
        match action {
            Action::View => self.can_view != 0,
            Action::Change => self.can_change != 0,
            Action::Delete => self.can_delete != 0,
        }
    }
}

/// Load every grant for one account. An empty result means the account has no
/// explicit grants and keeps the legacy unrestricted behaviour. A failed read
/// is returned as an error so callers can fail closed instead of accidentally
/// granting every table to a restricted account.
pub async fn grants(pool: &AnyPool, user_id: i64) -> Result<Vec<Grant>, sqlx::Error> {
    let rows = sqlx::query_as::<_, (i64, String, i64, i64, i64)>(
        "SELECT user_id, table_name, can_view, can_change, can_delete \
         FROM rust_admin_grant WHERE user_id = ? ORDER BY table_name",
    )
    .bind(user_id)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(
            |(user_id, table_name, can_view, can_change, can_delete)| Grant {
                user_id,
                table_name,
                can_view,
                can_change,
                can_delete,
            },
        )
        .collect())
}

pub fn allows(grants: &[Grant], table: &str, action: Action) -> bool {
    if grants.is_empty() {
        return true;
    }
    grants.iter().any(|grant| grant.permits(table, action))
}

/// Only unrestricted accounts may edit other accounts' permissions.
pub fn can_manage(grants: &[Grant]) -> bool {
    grants.is_empty()
        || grants
            .iter()
            .any(|grant| grant.table_name == "*" && grant.permits("*", Action::Change))
}

pub async fn replace(
    pool: &AnyPool,
    user_id: i64,
    table: &str,
    view: bool,
    change: bool,
    delete: bool,
) -> Result<(), sqlx::Error> {
    if !view && !change && !delete {
        sqlx::query("DELETE FROM rust_admin_grant WHERE user_id = ? AND table_name = ?")
            .bind(user_id)
            .bind(table)
            .execute(pool)
            .await?;
        return Ok(());
    }
    sqlx::query(
        "INSERT INTO rust_admin_grant (user_id, table_name, can_view, can_change, can_delete) \
         VALUES (?, ?, ?, ?, ?) \
         ON CONFLICT (user_id, table_name) DO UPDATE SET \
           can_view = excluded.can_view, can_change = excluded.can_change, \
           can_delete = excluded.can_delete",
    )
    .bind(user_id)
    .bind(table)
    .bind(i64::from(view))
    .bind(i64::from(change))
    .bind(i64::from(delete))
    .execute(pool)
    .await?;
    Ok(())
}

pub fn describe(action: Action) -> &'static str {
    action.as_str()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grant(table: &str, view: bool, change: bool, delete: bool) -> Grant {
        Grant {
            user_id: 1,
            table_name: table.to_string(),
            can_view: i64::from(view),
            can_change: i64::from(change),
            can_delete: i64::from(delete),
        }
    }

    #[test]
    fn legacy_staff_without_rows_keeps_full_access() {
        assert!(allows(&[], "core_tenant", Action::Delete));
        assert!(can_manage(&[]));
    }

    #[test]
    fn explicit_rows_narrow_access() {
        let grants = vec![grant("core_tenant", true, false, false)];
        assert!(allows(&grants, "core_tenant", Action::View));
        assert!(!allows(&grants, "core_tenant", Action::Change));
        assert!(!allows(&grants, "core_task", Action::View));
        assert!(!can_manage(&grants));
    }

    #[test]
    fn wildcard_rows_cover_every_table() {
        let grants = vec![grant("*", true, true, true)];
        assert!(allows(&grants, "core_task", Action::Delete));
        assert!(can_manage(&grants));
    }
}
