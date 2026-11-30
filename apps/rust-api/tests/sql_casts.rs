//! Guards the shared SQL dialect: identifier and JSON columns are TEXT in the
//! PostgreSQL schema, so binding them through `::uuid`/`?::jsonb` casts breaks
//! server-side writes. Only `::text` and `::timestamptz` casts are allowed.

use std::fs;
use std::path::Path;

fn rust_sources(dir: &Path, entries: &mut Vec<std::path::PathBuf>) {
    for entry in fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            rust_sources(&path, entries);
        } else if path.extension().and_then(|value| value.to_str()) == Some("rs") {
            entries.push(path);
        }
    }
}

#[test]
fn sql_bindings_do_not_cast_text_columns_to_uuid_or_jsonb() {
    let mut files = Vec::new();
    rust_sources(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
        &mut files,
    );
    let mut offenders = Vec::new();
    for path in files {
        let source = fs::read_to_string(&path).unwrap();
        for (index, line) in source.lines().enumerate() {
            if line.contains("::uuid") || line.contains("?::jsonb") || line.contains("'::jsonb") {
                offenders.push(format!("{}:{}", path.display(), index + 1));
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "text columns must be bound directly, not cast to uuid/jsonb: {offenders:?}"
    );
}
