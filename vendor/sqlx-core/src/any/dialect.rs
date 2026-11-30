//! SQLite-flavoured SQL compatibility for the `Any` driver.
//!
//! The platform stores its queries in one dialect: SQLite-style `?` binds and a
//! handful of SQLite scalar functions. Production runs PostgreSQL, where `?`
//! is not a bind placeholder. This module rewrites only the narrow, well-known
//! differences before the statement reaches the backend; SQLite connections
//! receive the original statement untouched.

use crate::sql_str::{AssertSqlSafe, SqlSafeStr, SqlStr};

/// Rewrite a statement for the backend reported by the `Any` driver.
pub(crate) fn normalize(backend: &str, sql: &str, argument_count: usize) -> SqlStr {
    if !backend.eq_ignore_ascii_case("PostgreSQL") {
        return AssertSqlSafe(sql.to_string()).into_sql_str();
    }
    let sql = placeholders(sql, argument_count);
    let sql = replace_all(&sql, "IFNULL(", "COALESCE(");
    let sql = replace_all(&sql, "strftime('%s','now')", "EXTRACT(EPOCH FROM CURRENT_TIMESTAMP)::bigint");
    let sql = replace_all(&sql, "strftime('%s', 'now')", "EXTRACT(EPOCH FROM CURRENT_TIMESTAMP)::bigint");
    let sql = rewrite_strftime(&sql);
    let sql = replace_all(
        &sql,
        "datetime('now', '+1209600 seconds')",
        "(CURRENT_TIMESTAMP + INTERVAL '1209600 seconds')",
    );
    let sql = replace_all(&sql, "datetime('now')", "CURRENT_TIMESTAMP");
    AssertSqlSafe(rewrite_json_extract(&sql)).into_sql_str()
}

fn replace_all(input: &str, needle: &str, replacement: &str) -> String {
    input.replace(needle, replacement)
}

/// Replace positional `?` binds with PostgreSQL `$n`, skipping quoted strings,
/// dollar-quoted bodies and comments. Extra `?` characters beyond the number of
/// bound arguments are left alone so JSON operators keep working.
fn placeholders(sql: &str, argument_count: usize) -> String {
    let mut out = String::with_capacity(sql.len() + 8);
    let bytes = sql.as_bytes();
    let mut index = 0;
    let mut bind = 0;
    let mut quote: Option<u8> = None;
    while index < bytes.len() {
        let byte = bytes[index];
        if let Some(delimiter) = quote {
            out.push(byte as char);
            if byte == delimiter {
                if index + 1 < bytes.len() && bytes[index + 1] == delimiter {
                    out.push(byte as char);
                    index += 2;
                    continue;
                }
                quote = None;
            } else if byte == b'\\' && delimiter == b'\'' && index + 1 < bytes.len() {
                out.push(bytes[index + 1] as char);
                index += 2;
                continue;
            }
            index += 1;
            continue;
        }
        if byte == b'\'' || byte == b'"' || byte == b'`' {
            quote = Some(byte);
            out.push(byte as char);
            index += 1;
            continue;
        }
        if byte == b'-' && bytes.get(index + 1) == Some(&b'-') {
            while index < bytes.len() && bytes[index] != b'\n' {
                out.push(bytes[index] as char);
                index += 1;
            }
            continue;
        }
        if byte == b'/' && bytes.get(index + 1) == Some(&b'*') {
            out.push_str("/*");
            index += 2;
            while index < bytes.len() {
                out.push(bytes[index] as char);
                if bytes[index] == b'*' && bytes.get(index + 1) == Some(&b'/') {
                    out.push('/');
                    index += 2;
                    break;
                }
                index += 1;
            }
            continue;
        }
        if byte == b'?' && bind < argument_count {
            let next = bytes[index + 1..]
                .iter()
                .find(|byte| !byte.is_ascii_whitespace())
                .copied();
            let json_operator = match next {
                Some(b'\'') | Some(b'"') | Some(b'|') | Some(b'&') => true,
                _ => false,
            };
            if !json_operator {
                bind += 1;
                out.push('$');
                out.push_str(&bind.to_string());
                index += 1;
                continue;
            }
        }
        out.push(byte as char);
        index += 1;
    }
    out
}

fn postgres_time_format(sqlite: &str) -> Option<String> {
    Some(
        match sqlite {
            "%Y-%m-%dT%H:%M:%fZ" => "YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"",
            "%Y-%m-%dT%H:%M:%SZ" => "YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"",
            "%Y-%m-%d %H:%M:%S" => "YYYY-MM-DD HH24:MI:SS",
            "%Y-%m-%d %H:%M:%f" => "YYYY-MM-DD HH24:MI:SS.MS",
            "%Y-%m-%d" => "YYYY-MM-DD",
            "%Y-%m" => "YYYY-MM",
            "%H:%M:%S" => "HH24:MI:SS",
            _ => return None,
        }
        .to_string(),
    )
}

/// Parse `strftime('<format>', <expr>)` and render `to_char(<expr> at UTC, '<fmt>')`.
fn rewrite_strftime(sql: &str) -> String {
    let mut out = String::with_capacity(sql.len());
    let mut rest = sql;
    while let Some(position) = rest.find("strftime(") {
        out.push_str(&rest[..position]);
        let inner = &rest[position + "strftime(".len()..];
        let Some(format) = quoted_prefix(inner) else {
            out.push_str(&rest[position..]);
            return out;
        };
        let (format_text, consumed) = format;
        let after_format = inner[consumed..].trim_start();
        if !after_format.starts_with(',') {
            out.push_str(&rest[position..]);
            return out;
        }
        let expression = after_format[1..].trim_start();
        let Some(close) = matching_paren(expression) else {
            out.push_str(&rest[position..]);
            return out;
        };
        let Some(pg_format) = postgres_time_format(format_text) else {
            out.push_str(&rest[position..]);
            return out;
        };
        let expression_text = expression[..close].trim();
        let expression_start = inner.len() - after_format.len() + 1;
        let expression_start = expression_start + after_format[1..].len() - expression.len();
        let consumed_total = expression_start + close + 1;
        out.push_str(&format!(
            "to_char({expression_text} AT TIME ZONE 'UTC', '{pg_format}')"
        ));
        rest = &inner[consumed_total..];
    }
    out.push_str(rest);
    out
}

fn quoted_prefix(input: &str) -> Option<(&str, usize)> {
    let rest = input.strip_prefix('\'')?;
    let end = rest.find('\'')?;
    Some((&rest[..end], end + 2))
}

fn matching_paren(input: &str) -> Option<usize> {
    let mut depth = 0_i32;
    for (offset, byte) in input.char_indices() {
        match byte {
            '(' => depth += 1,
            ')' if depth == 0 => return Some(offset),
            ')' => depth -= 1,
            _ => {}
        }
    }
    None
}

/// Parse `json_extract(<expr>, '$.field')` into `(<expr>::jsonb #>> '{field}')`.
fn rewrite_json_extract(sql: &str) -> String {
    let mut out = String::with_capacity(sql.len());
    let mut rest = sql;
    while let Some(position) = rest.find("json_extract(") {
        out.push_str(&rest[..position]);
        let inner = &rest[position + "json_extract(".len()..];
        let Some(comma) = top_level_comma(inner) else {
            out.push_str(&rest[position..]);
            return out;
        };
        let expression = inner[..comma].trim();
        let path = inner[comma + 1..].trim_start();
        let Some(field_path) = path.strip_prefix("'$.") else {
            out.push_str(&rest[position..]);
            return out;
        };
        let Some(field_end) = field_path.find('\'') else {
            out.push_str(&rest[position..]);
            return out;
        };
        let field = &field_path[..field_end];
        if field.is_empty() || !field.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '_') {
            out.push_str(&rest[position..]);
            return out;
        }
        let path_offset = inner[comma + 1..].len() - path.len();
        let after_path = &path[3 + field_end + 1..];
        if !after_path.trim_start().starts_with(')') {
            out.push_str(&rest[position..]);
            return out;
        }
        out.push_str(&format!("({expression}::jsonb #>> '{{{field}}}')"));
        let close_relative = comma + 1 + path_offset + 3 + field_end + 1;
        let after_close = &inner[close_relative..];
        let tail = after_close.trim_start();
        rest = &tail[1..];
    }
    out.push_str(rest);
    out
}

fn top_level_comma(input: &str) -> Option<usize> {
    let mut depth = 0_i32;
    let mut quote = false;
    for (offset, byte) in input.char_indices() {
        match byte {
            '\'' => quote = !quote,
            '(' if !quote => depth += 1,
            ')' if !quote => depth -= 1,
            ',' if !quote && depth == 0 => return Some(offset),
            _ => {}
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rewrites_question_binds_and_keeps_literals() {
        let result = normalize(
            "PostgreSQL",
            "SELECT * FROM t WHERE a = ? AND b = '?' AND c = ?::timestamptz",
            2,
        );
        assert_eq!(
            result.as_str(),
            "SELECT * FROM t WHERE a = $1 AND b = '?' AND c = $2::timestamptz"
        );
    }

    #[test]
    fn leaves_extra_question_marks_for_json_operators() {
        let result = normalize("PostgreSQL", "SELECT payload ? 'key' AND id = ?", 1);
        assert_eq!(result.as_str(), "SELECT payload ? 'key' AND id = $1");
    }

    #[test]
    fn rewrites_sqlite_time_and_json_helpers() {
        let result = normalize(
            "PostgreSQL",
            "SELECT strftime('%Y-%m-%dT%H:%M:%fZ', t.created_at) AS created, \
             json_extract(t.payload, '$.kind') AS kind FROM t WHERE id = ?",
            1,
        );
        assert_eq!(
            result.as_str(),
            "SELECT to_char(t.created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"') AS created, \
             (t.payload::jsonb #>> '{kind}') AS kind FROM t WHERE id = $1"
        );
    }

    #[test]
    fn sqlite_statements_are_untouched() {
        let result = normalize("SQLite", "SELECT ?", 1);
        assert_eq!(result.as_str(), "SELECT ?");
    }
}
