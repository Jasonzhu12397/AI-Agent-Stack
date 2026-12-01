//! Static guard: every INSERT column in `src/` must exist in the migrated schema.
//!
//! Hand-written DDL in tests hides drift, so this boots the real SQLite migration
//! chain, introspects the resulting tables and then checks the `INSERT INTO <table> (...)`
//! column lists found across the source tree.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use ai_agent_stack_api::config::Config;
use ai_agent_stack_api::proxy::AppState;

const SECRET: &str = "local-only-change-before-production";

async fn migrated_schema() -> (BTreeMap<String, BTreeSet<String>>, PathBuf) {
    let path = std::env::temp_dir().join(format!("rust-schema-{}.sqlite3", uuid::Uuid::new_v4()));
    std::fs::File::create(&path).unwrap();
    let url = format!("sqlite://{}", path.display());
    let state = AppState::new(Config::for_test(
        "127.0.0.1:0".into(),
        url.clone(),
        Some(SECRET.to_string()),
    ))
    .unwrap();
    state.migrate_identity().await.unwrap();

    sqlx::any::install_default_drivers();
    let pool = sqlx::AnyPool::connect(&url).await.unwrap();
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'",
    )
    .fetch_all(&pool)
    .await
    .unwrap();

    let mut schema = BTreeMap::new();
    for table in tables {
        let pragma = format!("PRAGMA table_info(\"{}\")", table);
        let rows: Vec<(i64, String)> = sqlx::query_as(sqlx::AssertSqlSafe(pragma.clone()))
            .fetch_all(&pool)
            .await
            .unwrap();
        let columns: BTreeSet<String> = rows.into_iter().map(|(_, column)| column).collect();
        schema.insert(table, columns);
    }
    let _ = pool.close().await;
    (schema, path)
}

/// Pulls `table -> [columns]` pairs out of `INSERT INTO <table> (a, b, c)` calls.
fn insert_columns(source: &str) -> Vec<(String, Vec<String>)> {
    let mut found = Vec::new();
    let needle = "INSERT INTO ";
    let mut rest = source;
    while let Some(index) = rest.find(needle) {
        rest = &rest[index + needle.len()..];
        let table: String = rest
            .chars()
            .take_while(|c| c.is_alphanumeric() || *c == '_')
            .collect();
        let after_table = rest[table.len()..].trim_start();
        if !after_table.starts_with('(') {
            continue;
        }
        let Some(end) = after_table.find(')') else {
            continue;
        };
        let body = &after_table[1..end];
        if body.contains('\'') || body.contains('?') || body.contains("::") {
            continue;
        }
        let columns: Vec<String> = body
            .split(',')
            .map(|column| column.trim().to_string())
            .filter(|column| {
                !column.is_empty() && column.chars().all(|c| c.is_alphanumeric() || c == '_')
            })
            .collect();
        if !table.is_empty() && !columns.is_empty() {
            found.push((table, columns));
        }
    }
    found
}

fn source_files(dir: &Path, into: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            source_files(&path, into);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            into.push(path);
        }
    }
}

#[tokio::test]
async fn insert_columns_exist_in_the_migrated_schema() {
    let (schema, path) = migrated_schema().await;
    let mut files = Vec::new();
    source_files(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
        &mut files,
    );

    let mut problems = Vec::new();
    for file in files {
        let source = std::fs::read_to_string(&file).unwrap();
        for (table, columns) in insert_columns(&source) {
            let Some(known) = schema.get(&table) else {
                continue;
            };
            for column in columns {
                if !known.contains(&column) {
                    problems.push(format!(
                        "{}: INSERT INTO {} references unknown column {}",
                        file.display(),
                        table,
                        column
                    ));
                }
            }
        }
    }
    let _ = std::fs::remove_file(&path);
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// The integer spellings `= 1` and `= 0` work on SQLite but fail on PostgreSQL
/// (`boolean = integer`), so boolean columns must be compared with keywords.
#[tokio::test]
async fn boolean_columns_are_compared_with_keywords() {
    let path = std::env::temp_dir().join(format!("rust-bools-{}.sqlite3", uuid::Uuid::new_v4()));
    std::fs::File::create(&path).unwrap();
    let url = format!("sqlite://{}", path.display());
    let state = AppState::new(Config::for_test(
        "127.0.0.1:0".into(),
        url.clone(),
        Some(SECRET.to_string()),
    ))
    .unwrap();
    state.migrate_identity().await.unwrap();
    sqlx::any::install_default_drivers();
    let pool = sqlx::AnyPool::connect(&url).await.unwrap();
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    let mut booleans = BTreeSet::new();
    for table in tables {
        let rows: Vec<(i64, String, String)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "PRAGMA table_info(\"{table}\")"
        )))
        .fetch_all(&pool)
        .await
        .unwrap();
        for (_, column, kind) in rows {
            if kind.to_ascii_uppercase().contains("BOOL") {
                booleans.insert(column);
            }
        }
    }
    pool.close().await;
    let _ = std::fs::remove_file(&path);
    assert!(
        booleans.len() > 5,
        "boolean column introspection found too few columns: {booleans:?}"
    );

    let mut files = Vec::new();
    source_files(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
        &mut files,
    );
    let mut problems = Vec::new();
    for file in files {
        let source = std::fs::read_to_string(&file).unwrap();
        for (index, line) in source.lines().enumerate() {
            for (needle, keyword) in [("= 1", "TRUE"), ("= 0", "FALSE")] {
                let Some(at) = line.find(needle) else {
                    continue;
                };
                let after = line[at + needle.len()..].chars().next();
                // Rust literals such as `let mut enabled = 0usize;` are not SQL.
                if !matches!(after, None | Some(' ') | Some(',') | Some(')')) {
                    continue;
                }
                let before = line[..at].trim_end();
                let ident = before
                    .rsplit(|c: char| !(c.is_alphanumeric() || c == '_'))
                    .next()
                    .unwrap_or("");
                if booleans.contains(ident) {
                    problems.push(format!(
                        "{}:{}: boolean column {ident} should be compared with {keyword}",
                        file.display(),
                        index + 1
                    ));
                }
            }
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}
