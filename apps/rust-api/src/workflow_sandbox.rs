//! Bridge from a workflow `code` node to the namespace-isolated runner.
//!
//! The runner is a separate binary so a workflow process never executes
//! untrusted source in the API process. It fails closed when the sandbox
//! binary or its Linux namespace support is missing; there is no fallback that
//! would run code directly on the host.

use std::path::PathBuf;
use std::process::Stdio;

use serde_json::{json, Value};

const MAX_SOURCE_BYTES: usize = 32_768;

pub fn validate(language: &str, source: &str, timeout_seconds: i64) -> Result<(), String> {
    if !matches!(language, "python" | "shell") {
        return Err("code node language must be python or shell.".into());
    }
    if source.trim().is_empty() {
        return Err("code node source cannot be empty.".into());
    }
    if source.len() > MAX_SOURCE_BYTES {
        return Err("code node source must be at most 32 KiB.".into());
    }
    if !(1..=30).contains(&timeout_seconds) {
        return Err("code node timeout_seconds must be 1-30.".into());
    }
    Ok(())
}

fn runner_path() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("WORKFLOW_SANDBOX_RUNNER") {
        let path = PathBuf::from(explicit);
        if path.is_file() {
            return Some(path);
        }
    }
    let current = std::env::current_exe().ok()?;
    let mut candidates = vec![current.parent()?.join("sandbox_runner")];
    if let Some(grandparent) = current.parent().and_then(|parent| parent.parent()) {
        candidates.push(grandparent.join("sandbox_runner"));
    }
    candidates.into_iter().find(|path| path.is_file())
}

pub async fn execute(language: &str, source: &str, timeout_seconds: i64) -> Result<Value, String> {
    validate(language, source, timeout_seconds)?;
    let runner = runner_path().ok_or_else(|| {
        "SANDBOX_UNAVAILABLE: sandbox runner is not installed; code nodes are disabled.".to_string()
    })?;
    let request = json!({
        "language": language,
        "source": source,
        "timeout_seconds": timeout_seconds,
    });
    let task = tokio::task::spawn_blocking(move || {
        use std::io::Write;
        let mut child = std::process::Command::new(runner)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| format!("SANDBOX_UNAVAILABLE: {error}"))?;
        if let Some(stdin) = child.stdin.as_mut() {
            stdin
                .write_all(request.to_string().as_bytes())
                .map_err(|error| format!("SANDBOX_UNAVAILABLE: {error}"))?;
        }
        let output = child
            .wait_with_output()
            .map_err(|error| format!("SANDBOX_UNAVAILABLE: {error}"))?;
        let text = String::from_utf8_lossy(&output.stdout);
        let payload: Value = serde_json::from_str(text.trim()).map_err(|_| {
            format!(
                "SANDBOX_FAILED: {}",
                String::from_utf8_lossy(&output.stderr)
            )
        })?;
        Ok::<Value, String>(payload)
    });
    let result = tokio::time::timeout(
        std::time::Duration::from_secs((timeout_seconds.clamp(1, 30) as u64) + 8),
        task,
    )
    .await
    .map_err(|_| "SANDBOX_TIMEOUT: sandbox runner did not respond.".to_string())?
    .map_err(|error| format!("SANDBOX_UNAVAILABLE: {error}"))??;
    let exit_code = result.get("exit_code").and_then(Value::as_i64).unwrap_or(1);
    if result
        .get("timed_out")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        return Err("SANDBOX_TIMEOUT: code node exceeded its time limit.".into());
    }
    if exit_code != 0 {
        return Err(format!(
            "CODE_NODE_FAILED: exit {}: {}",
            exit_code,
            result
                .get("stderr")
                .and_then(Value::as_str)
                .unwrap_or("")
                .chars()
                .take(400)
                .collect::<String>()
        ));
    }
    Ok(json!({
        "stdout": result.get("stdout").cloned().unwrap_or_else(|| json!("")),
        "stderr": result.get("stderr").cloned().unwrap_or_else(|| json!("")),
        "exit_code": exit_code,
        "language": language,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_unsafe_requests_before_the_runner_is_touched() {
        assert!(validate("ruby", "puts 1", 5).is_err());
        assert!(validate("shell", "   ", 5).is_err());
        assert!(validate("python", "print(1)", 0).is_err());
        assert!(validate("python", &"x".repeat(MAX_SOURCE_BYTES + 1), 5).is_err());
        assert!(validate("python", "print(1)", 5).is_ok());
    }

    #[tokio::test]
    async fn executes_shell_in_the_isolated_runner() {
        if runner_path().is_none() {
            return;
        }
        let result = execute("shell", "echo sandboxed", 5).await.unwrap();
        assert_eq!(result["stdout"], "sandboxed\n");
        assert_eq!(result["exit_code"], 0);
    }
}
