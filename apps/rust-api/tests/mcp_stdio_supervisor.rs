#![cfg(unix)]

use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};

fn supervisor() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_mcp_stdio_supervisor"));
    command.args(["--workdir", "/tmp"]);
    command
}

#[test]
fn relays_frames_to_an_untrusted_child() {
    let mut child = supervisor()
        .args(["--", "/bin/cat"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin
        .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1}\n")
        .unwrap();
    stdin.flush().unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    assert_eq!(line.trim(), "{\"jsonrpc\":\"2.0\",\"id\":1}");
    drop(stdin);
    assert!(child.wait().unwrap().success());
}

#[test]
fn does_not_inherit_unlisted_environment_variables() {
    std::env::set_var("MCP_SUPERVISOR_LEAK", "secret");
    let output = supervisor()
        .args([
            "--",
            "/bin/sh",
            "-c",
            "printf '%s\\n' \"${MCP_SUPERVISOR_LEAK:-scrubbed}\"",
        ])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "scrubbed");
}

#[test]
fn rejects_a_frame_above_the_limit() {
    let mut child = supervisor()
        .args(["--max-frame-bytes", "1024", "--", "/bin/cat"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let oversized = format!("{}\n", "x".repeat(4096));
    let _ = stdin.write_all(oversized.as_bytes());
    drop(stdin);
    assert!(!child.wait().unwrap().success());
}

#[test]
fn kills_a_child_that_exceeds_the_wall_clock_timeout() {
    let started = std::time::Instant::now();
    let status = supervisor()
        .args(["--timeout-seconds", "1", "--", "/bin/sleep", "5"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(!status.success());
    assert!(started.elapsed() < std::time::Duration::from_secs(4));
}

#[test]
fn refuses_a_relative_command_or_missing_separator() {
    let status = supervisor()
        .args(["--", "cat"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(2));
}

#[test]
fn rejects_an_out_of_range_memory_limit() {
    let status = supervisor()
        .args(["--max-memory-mib", "8", "--", "/bin/cat"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(2));
}

#[test]
fn refuses_a_world_writable_workdir_without_the_sticky_bit() {
    use std::os::unix::fs::PermissionsExt;
    let dir = std::env::temp_dir().join(format!("mcp-open-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o777)).unwrap();
    let status = Command::new(env!("CARGO_BIN_EXE_mcp_stdio_supervisor"))
        .args(["--workdir", dir.to_str().unwrap(), "--", "/bin/cat"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(2));
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn container_mode_passes_isolation_flags_to_the_runtime() {
    use std::os::unix::fs::PermissionsExt;
    let root = std::env::temp_dir().join(format!("mcp-container-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let record = root.join("args.txt");
    let shim = root.join("docker");
    std::fs::write(
        &shim,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\nexec /bin/cat\n",
            record.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!(
        "{}:{}",
        root.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let mut child = Command::new(env!("CARGO_BIN_EXE_mcp_stdio_supervisor"))
        .args([
            "--workdir",
            root.to_str().unwrap(),
            "--container-image",
            "example/mcp@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "--",
            "/bin/cat",
        ])
        .env("PATH", path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin
        .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":7}\n")
        .unwrap();
    stdin.flush().unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    assert_eq!(line.trim(), "{\"jsonrpc\":\"2.0\",\"id\":7}");
    drop(stdin);
    assert!(child.wait().unwrap().success());
    let recorded = std::fs::read_to_string(&record).unwrap();
    for expected in [
        "run",
        "--rm",
        "--network\nnone",
        "--read-only",
        "--cap-drop\nALL",
        "--security-opt\nno-new-privileges",
        "--pids-limit\n64",
        "--memory\n512m",
        "--cpus\n1",
        "--user\n",
        "--volume",
        "example/mcp@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "/bin/cat",
    ] {
        assert!(
            recorded.contains(expected),
            "missing {expected}: {recorded}"
        );
    }
    assert!(recorded.contains(&format!("{}:/workspace:rw", root.display())));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn refuses_an_unpinned_container_image_by_default() {
    let output = supervisor()
        .args(["--container-image", "example/mcp:latest", "--", "/bin/cat"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("repo@sha256"));
}

#[test]
fn namespace_mode_relays_frames() {
    let probe = Command::new("unshare")
        .args([
            "--user",
            "--map-root-user",
            "--mount",
            "--pid",
            "--net",
            "--ipc",
            "--uts",
            "--fork",
            "--kill-child",
            "/bin/true",
        ])
        .output();
    if probe.map(|output| !output.status.success()).unwrap_or(true) {
        return;
    }
    let mut child = supervisor()
        .args(["--namespace-isolation", "--", "/bin/cat"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin
        .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":7}\n")
        .unwrap();
    stdin.flush().unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    assert_eq!(line.trim(), "{\"jsonrpc\":\"2.0\",\"id\":7}");
    drop(stdin);
    assert!(child.wait().unwrap().success());
}
