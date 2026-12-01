//! Guard against new SQLite-only date SQL.
//!
//! SQLite spells date arithmetic `datetime('now', '-60 seconds')` and renders
//! timestamps with `strftime(...)`. PostgreSQL has neither. Every statement that
//! uses them must therefore choose its fragment by dialect (see
//! `src/sqldialect.rs`), otherwise the PostgreSQL deployment fails at runtime
//! where the SQLite test suite cannot see it.

use std::fs;
use std::path::Path;

fn is_function_start(line: &str) -> bool {
    let trimmed = line.trim_start();
    let mut rest = trimmed;
    for prefix in ["pub(crate) ", "pub(super) ", "pub ", "const ", "async "] {
        if let Some(tail) = rest.strip_prefix(prefix) {
            rest = tail;
        }
    }
    rest.starts_with("fn ")
}

fn sqlite_date_fragments(line: &str) -> bool {
    line.contains("datetime('now'") || line.contains("strftime('")
}

#[test]
fn every_sqlite_date_fragment_selects_its_dialect() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut offenders = Vec::new();
    for entry in fs::read_dir(&src).expect("src is readable") {
        let path = entry.expect("directory entry").path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("rs") {
            continue;
        }
        if path.file_name().and_then(|name| name.to_str()) == Some("sqldialect.rs") {
            continue;
        }
        let text = fs::read_to_string(&path).expect("source file is readable");
        let lines: Vec<&str> = text.lines().collect();
        let starts: Vec<usize> = lines
            .iter()
            .enumerate()
            .filter(|(_, line)| is_function_start(line))
            .map(|(index, _)| index)
            .collect();
        for (index, line) in lines.iter().enumerate() {
            if !sqlite_date_fragments(line) {
                continue;
            }
            let Some(&begin) = starts.iter().rev().find(|start| **start <= index) else {
                continue;
            };
            let end = starts
                .iter()
                .find(|start| **start > begin)
                .copied()
                .unwrap_or(lines.len());
            let body = lines[begin..end].join("\n");
            if !body.contains("postgres") {
                offenders.push(format!(
                    "{}:{} in `{}`",
                    path.file_name()
                        .and_then(|name| name.to_str())
                        .unwrap_or("?"),
                    index + 1,
                    lines[begin].trim()
                ));
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "SQLite-only date SQL without a dialect branch:\n{}",
        offenders.join("\n")
    );
}
