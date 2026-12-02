//! Dialect-aware SQL fragments.
//!
//! `sqlx::Any` binds Rust strings as text, so PostgreSQL rejects them wherever
//! the column is `timestamptz` or `boolean`. SQLite accepts plain placeholders,
//! PostgreSQL needs an explicit cast or a typed literal, and keeping those
//! fragments in one place stops the two dialects from drifting apart.

/// Placeholder for a timestamp bind: `?::timestamptz` on PostgreSQL, `?` on SQLite.
pub fn timestamp(postgres: bool) -> &'static str {
    if postgres {
        "?::timestamptz"
    } else {
        "?"
    }
}

/// Two timestamp placeholders separated by a comma.
pub fn timestamps(postgres: bool) -> &'static str {
    if postgres {
        "?::timestamptz, ?::timestamptz"
    } else {
        "?, ?"
    }
}

/// Boolean literal for a fixed value: `TRUE`/`FALSE` on PostgreSQL, `1`/`0` on SQLite.
pub fn boolean(postgres: bool, value: bool) -> &'static str {
    match (postgres, value) {
        (true, true) => "TRUE",
        (true, false) => "FALSE",
        (false, true) => "1",
        (false, false) => "0",
    }
}

/// `INSERT` for a chat message whose `error_code` is the empty literal.
pub fn chat_message_insert(postgres: bool, assistant: bool) -> String {
    let timestamp = timestamp(postgres);
    if assistant {
        format!(
            "INSERT INTO core_agentchatmessage (id, thread_id, role, content, author_id, context, \
             usage, tool_calls, error_code, created_at) VALUES (?, ?, 'assistant', ?, NULL, '{{}}', \
             ?, ?, '', {timestamp})"
        )
    } else {
        format!(
            "INSERT INTO core_agentchatmessage (id, thread_id, role, content, author_id, context, \
             usage, tool_calls, error_code, created_at) VALUES (?, ?, 'user', ?, ?, ?, '{{}}', '[]', \
             '', {timestamp})"
        )
    }
}

/// `INSERT` for an assistant chat message that binds the error code.
pub fn chat_message_insert_with_error(postgres: bool) -> String {
    format!(
        "INSERT INTO core_agentchatmessage (id, thread_id, role, content, author_id, context, \
         usage, tool_calls, error_code, created_at) VALUES (?, ?, 'assistant', ?, NULL, '{{}}', \
         ?, ?, ?, {})",
        timestamp(postgres)
    )
}

/// Backend-specific floating point type used when exposing cost columns.
pub fn float_type(postgres: bool) -> &'static str {
    if postgres {
        "DOUBLE PRECISION"
    } else {
        "REAL"
    }
}

/// `UPDATE` for a chat thread; booleans are literals and the timestamp is
/// cast so PostgreSQL accepts the text bind.
pub fn chat_thread_update(postgres: bool, archived: bool, plan_first: bool) -> String {
    format!(
        "UPDATE core_agentchatthread SET title = ?, model_config_id = ?, archived = {}, \
         execution_target = ?, external_agent_id = ?, effort = ?, goal = ?, plan_first = {}, \
         updated_at = {} WHERE CAST(id AS TEXT) = ?",
        boolean(postgres, archived),
        boolean(postgres, plan_first),
        timestamp(postgres)
    )
}

/// Bumps a thread's `updated_at` with a dialect-correct timestamp bind.
pub fn chat_thread_touch(postgres: bool) -> String {
    format!(
        "UPDATE core_agentchatthread SET updated_at = {} WHERE CAST(id AS TEXT) = ?",
        timestamp(postgres)
    )
}

/// The current instant, as SQL.
pub fn now(postgres: bool) -> &'static str {
    if postgres {
        "NOW()"
    } else {
        "datetime('now')"
    }
}

/// `n` seconds before the current instant, used by heartbeat freshness checks:
/// `datetime('now', '-60 seconds')` on SQLite, `NOW() - INTERVAL '60 seconds'`
/// on PostgreSQL.
pub fn now_minus(postgres: bool, seconds: u32) -> String {
    if postgres {
        format!("NOW() - INTERVAL '{seconds} seconds'")
    } else {
        format!("datetime('now', '-{seconds} seconds')")
    }
}

/// Renders a naive `TIMESTAMP` column with millisecond precision:
/// `strftime('%Y-%m-%d %H:%M:%f', column)` on SQLite, `to_char` on PostgreSQL.
/// The column is stored in UTC, so no zone conversion is applied.
pub fn timestamp_millis(postgres: bool, column: &str) -> String {
    if postgres {
        format!("to_char({column}, 'YYYY-MM-DD HH24:MI:SS.MS')")
    } else {
        format!("strftime('%Y-%m-%d %H:%M:%f', {column})")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn current_instant_is_spelled_per_dialect() {
        assert_eq!(now(true), "NOW()");
        assert_eq!(now(false), "datetime('now')");
    }

    #[test]
    fn freshness_windows_keep_their_sign() {
        assert_eq!(now_minus(true, 60), "NOW() - INTERVAL '60 seconds'");
        assert_eq!(now_minus(false, 60), "datetime('now', '-60 seconds')");
        assert_eq!(
            now_minus(true, 1209600),
            "NOW() - INTERVAL '1209600 seconds'"
        );
    }

    #[test]
    fn millisecond_rendering_matches_the_sqlite_format() {
        assert_eq!(
            timestamp_millis(true, "observed_at"),
            "to_char(observed_at, 'YYYY-MM-DD HH24:MI:SS.MS')"
        );
        assert_eq!(
            timestamp_millis(false, "observed_at"),
            "strftime('%Y-%m-%d %H:%M:%f', observed_at)"
        );
    }
}
