//! Run one third-party MCP stdio server with bounded resources and a scrubbed
//! environment.
//!
//! Usage:
//!   mcp_stdio_supervisor --workdir /tmp/mcp -- <absolute-command> [args...]
//!
//! Only newline-delimited JSON-RPC frames are relayed. The supervisor never
//! parses or authorizes tool calls: it is a process boundary, not an MCP
//! server. The platform bridge remains responsible for authentication.
//!
//! Isolation applied here:
//! - `env_clear` plus a small inherited allowlist and explicit `--env` pairs;
//! - no shell, an absolute executable, a private working directory;
//! - `setrlimit` for core dumps, address space, file descriptors, processes,
//!   file size and CPU, plus `PR_SET_NO_NEW_PRIVS` and a private umask;
//! - a wall-clock timeout, bounded frame size, bounded total stdout volume;
//! - stderr is discarded so the protocol stream stays clean.
//!
//! With `--container-image` the server runs inside a Docker/Podman container
//! instead of on the host: no network, a read-only root filesystem, all
//! capabilities dropped, `no-new-privileges`, a PID limit, a memory/CPU cap and
//! a single read-write bind mount for the work directory. Without that option,
//! `--namespace-isolation` still gives the server private user, PID, network,
//! IPC, UTS and mount namespaces through `unshare`, which removes host network
//! access and host process signalling but shares the host filesystem tree.
//! Running on the bare host with resource limits only is the least isolated
//! mode, so untrusted local servers should use one of the two isolation flags.

use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

const DEFAULT_FRAME_BYTES: usize = 1024 * 1024;
const DEFAULT_OUTPUT_BYTES: usize = 16 * 1024 * 1024;
const DEFAULT_TIMEOUT_SECONDS: u64 = 3600;
const DEFAULT_MEMORY_MIB: u64 = 512;
const CHILD_ENV_ALLOWLIST: [&str; 8] = [
    "PATH",
    "HOME",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "TMPDIR",
    "TZ",
    "SSL_CERT_FILE",
];

struct Config {
    command: PathBuf,
    args: Vec<String>,
    workdir: PathBuf,
    env: Vec<(String, String)>,
    frame_bytes: usize,
    output_bytes: usize,
    timeout: Duration,
    memory_mib: u64,
    container_image: Option<String>,
    namespace_isolation: bool,
}

fn usage(message: &str) -> ! {
    eprintln!("mcp_stdio_supervisor: {message}");
    eprintln!(
        "usage: mcp_stdio_supervisor [--workdir DIR] [--timeout-seconds N] \
         [--max-frame-bytes N] [--max-output-bytes N] [--max-memory-mib N] \
         [--container-image IMAGE] [--allow-mutable-image] [--namespace-isolation] [--env KEY=VALUE]... \
         -- <absolute-command> [args...]"
    );
    std::process::exit(2);
}

fn number<T: std::str::FromStr>(flag: &str, value: Option<String>, fallback: T) -> T {
    match value {
        Some(value) => match value.parse::<T>() {
            Ok(parsed) => parsed,
            Err(_) => usage(&format!("{flag} requires a number")),
        },
        None => fallback,
    }
}

fn parse() -> Config {
    let mut args = std::env::args().skip(1);
    let mut workdir: Option<PathBuf> = None;
    let mut env: Vec<(String, String)> = Vec::new();
    let mut timeout = DEFAULT_TIMEOUT_SECONDS;
    let mut frame_bytes = DEFAULT_FRAME_BYTES;
    let mut output_bytes = DEFAULT_OUTPUT_BYTES;
    let mut memory_mib = DEFAULT_MEMORY_MIB;
    let mut container_image: Option<String> = None;
    let mut allow_mutable_image = false;
    let mut namespace_isolation = false;
    let mut command: Option<PathBuf> = None;
    let mut command_args: Vec<String> = Vec::new();
    while let Some(argument) = args.next() {
        if command.is_some() {
            command_args.push(argument);
            continue;
        }
        match argument.as_str() {
            "--" => {
                command = Some(PathBuf::from(args.next().unwrap_or_else(|| {
                    usage("-- must be followed by an absolute command")
                })));
                command_args.extend(args.by_ref());
            }
            "--workdir" => workdir = Some(PathBuf::from(args.next().unwrap_or_default())),
            "--env" => {
                let pair = args.next().unwrap_or_default();
                let Some((key, value)) = pair.split_once('=') else {
                    usage("--env requires KEY=VALUE");
                };
                if key.is_empty() || key.len() > 128 || value.contains('\0') || env.len() >= 16 {
                    usage("--env keys and values are invalid");
                }
                env.push((key.to_string(), value.to_string()));
            }
            "--timeout-seconds" => timeout = number("--timeout-seconds", args.next(), timeout),
            "--max-frame-bytes" => {
                frame_bytes = number("--max-frame-bytes", args.next(), frame_bytes)
            }
            "--max-output-bytes" => {
                output_bytes = number("--max-output-bytes", args.next(), output_bytes)
            }
            "--max-memory-mib" => memory_mib = number("--max-memory-mib", args.next(), memory_mib),
            "--container-image" => {
                let image = args.next().unwrap_or_default();
                let valid = !image.is_empty()
                    && image.len() <= 255
                    && !image.starts_with('-')
                    && !image.contains(char::is_whitespace)
                    && !image.contains('\0')
                    && image.chars().all(|character| {
                        character.is_ascii_alphanumeric()
                            || matches!(character, '.' | '_' | '/' | '-' | ':' | '@')
                    });
                if !valid {
                    usage("--container-image must be a valid image reference");
                }
                container_image = Some(image);
            }
            "--allow-mutable-image" => allow_mutable_image = true,
            "--namespace-isolation" => namespace_isolation = true,
            _ => usage(&format!("unknown argument {argument}")),
        }
    }
    let command = command.unwrap_or_else(|| usage("an absolute command is required after --"));
    if container_image.is_none() {
        if !command.is_absolute() {
            usage("the command must be an absolute path");
        }
        if !command.is_file() {
            usage("the command does not exist");
        }
    } else if command.as_os_str().to_string_lossy().trim().is_empty() {
        usage("the container command must not be empty");
    }
    if let Some(image) = container_image.as_deref() {
        let digest_pinned = image.split_once("@sha256:").is_some_and(|(_, digest)| {
            digest.len() == 64
                && digest
                    .chars()
                    .all(|character| character.is_ascii_hexdigit())
        });
        if !digest_pinned && !allow_mutable_image {
            usage("--container-image must be pinned as repo@sha256:<digest>; pass --allow-mutable-image to accept a mutable tag");
        }
    }
    if namespace_isolation && container_image.is_some() {
        usage("--namespace-isolation cannot be combined with --container-image");
    }
    if namespace_isolation && unshare_path().is_none() {
        usage("--namespace-isolation requires unshare from util-linux");
    }
    if timeout == 0 || timeout > 86_400 {
        usage("--timeout-seconds must be between 1 and 86400");
    }
    if !(1024..=DEFAULT_FRAME_BYTES).contains(&frame_bytes) {
        usage("--max-frame-bytes must be between 1024 and 1048576");
    }
    if !(4096..=1024 * 1024 * 1024).contains(&output_bytes) {
        usage("--max-output-bytes must be between 4096 and 1073741824");
    }
    if !(64..=4096).contains(&memory_mib) {
        usage("--max-memory-mib must be between 64 and 4096");
    }
    let workdir = match workdir {
        Some(path) => path,
        None => {
            let path = std::env::temp_dir().join(format!("mcp-stdio-{}", std::process::id()));
            std::fs::create_dir_all(&path).unwrap_or_else(|error| {
                usage(&format!("cannot create workdir: {error}"));
            });
            path
        }
    };
    if !workdir.is_absolute() || !workdir.is_dir() {
        usage("--workdir must be an existing absolute directory");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&workdir)
            .map(|metadata| metadata.permissions().mode())
            .unwrap_or(0);
        // A sticky world-writable directory such as /tmp is tolerated: other
        // users cannot remove entries this process creates. A plain
        // world-writable directory is not.
        if mode & 0o002 != 0 && mode & 0o1000 == 0 {
            usage("--workdir must not be world-writable without the sticky bit");
        }
    }
    Config {
        command,
        args: command_args,
        workdir,
        env,
        frame_bytes,
        output_bytes,
        timeout: Duration::from_secs(timeout),
        memory_mib,
        container_image,
        namespace_isolation,
    }
}

fn valid_env_name(name: &str) -> bool {
    let mut characters = name.chars();
    matches!(characters.next(), Some(first) if first.is_ascii_alphabetic() || first == '_')
        && characters.all(|character| character.is_ascii_alphanumeric() || character == '_')
}

fn container_command(config: &Config, image: &str) -> Result<tokio::process::Command, String> {
    let workdir = config.workdir.to_string_lossy();
    if workdir.contains(':') || workdir.contains(',') {
        return Err("--workdir cannot contain ':' or ',' in container mode".into());
    }
    let mut command = tokio::process::Command::new("docker");
    command
        .arg("run")
        .arg("--rm")
        .arg("-i")
        .arg("--network")
        .arg("none")
        .arg("--read-only")
        .arg("--cap-drop")
        .arg("ALL")
        .arg("--security-opt")
        .arg("no-new-privileges")
        .arg("--pids-limit")
        .arg("64")
        .arg("--memory")
        .arg(format!("{}m", config.memory_mib))
        .arg("--cpus")
        .arg("1")
        .arg("--tmpfs")
        .arg("/tmp:rw,noexec,nosuid,size=64m")
        .arg("--user")
        .arg(format!("{}:{}", unsafe { libc::getuid() }, unsafe {
            libc::getgid()
        }))
        .arg("--volume")
        .arg(format!("{workdir}:/workspace:rw"))
        .arg("--workdir")
        .arg("/workspace");
    for name in CHILD_ENV_ALLOWLIST {
        if let Ok(value) = std::env::var(name) {
            command.arg("-e").arg(format!("{name}={value}"));
        }
    }
    for (key, value) in &config.env {
        if CHILD_ENV_ALLOWLIST.contains(&key.as_str()) {
            return Err(format!("--env cannot override inherited {key}"));
        }
        if !valid_env_name(key) {
            return Err(format!("--env name {key} is invalid"));
        }
        command.arg("-e").arg(format!("{key}={value}"));
    }
    command
        .arg(image)
        .arg(&config.command)
        .args(&config.args)
        .current_dir(&config.workdir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .env_clear()
        .env(
            "PATH",
            std::env::var("PATH").unwrap_or_else(|_| "/usr/local/bin:/usr/bin:/bin".into()),
        )
        .kill_on_drop(true);
    Ok(command)
}

fn unshare_path() -> Option<&'static str> {
    ["/usr/bin/unshare", "/bin/unshare"]
        .into_iter()
        .find(|path| Path::new(path).is_file())
}

fn namespace_command(config: &Config) -> Result<tokio::process::Command, String> {
    let unshare = unshare_path().ok_or("--namespace-isolation requires unshare")?;
    let mut command = tokio::process::Command::new(unshare);
    command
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
        ])
        .arg(&config.command)
        .args(&config.args)
        .current_dir(&config.workdir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .env_clear()
        .kill_on_drop(true);
    for name in CHILD_ENV_ALLOWLIST {
        if let Ok(value) = std::env::var(name) {
            command.env(name, value);
        }
    }
    for (key, value) in &config.env {
        if CHILD_ENV_ALLOWLIST.contains(&key.as_str()) {
            return Err(format!("--env cannot override inherited {key}"));
        }
        if !valid_env_name(key) {
            return Err(format!("--env name {key} is invalid"));
        }
        command.env(key, value);
    }
    Ok(command)
}

fn build_child(config: &Config) -> Result<tokio::process::Child, String> {
    let mut command = if let Some(image) = config.container_image.as_deref() {
        container_command(config, image)?
    } else if config.namespace_isolation {
        namespace_command(config)?
    } else {
        let mut command = tokio::process::Command::new(&config.command);
        command
            .args(&config.args)
            .current_dir(&config.workdir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .env_clear()
            .kill_on_drop(true);
        for name in CHILD_ENV_ALLOWLIST {
            if let Ok(value) = std::env::var(name) {
                command.env(name, value);
            }
        }
        for (key, value) in &config.env {
            if CHILD_ENV_ALLOWLIST.contains(&key.as_str()) {
                return Err(format!("--env cannot override inherited {key}"));
            }
            if !valid_env_name(key) {
                return Err(format!("--env name {key} is invalid"));
            }
            command.env(key, value);
        }
        command
    };
    #[cfg(unix)]
    {
        let file_limit = config.output_bytes as u64;
        let cpu_limit = config.timeout.as_secs().saturating_add(5);
        let address_space = config.memory_mib.saturating_mul(1024 * 1024);
        // RLIMIT_NPROC is a per-real-uid task count, not a per-child budget. When the
        // child is `unshare --fork`, the wrapper itself must fork, and the limit would
        // be charged against every task the service account already owns on the host.
        // A busy host therefore makes `unshare` fail with EAGAIN even though the plugin
        // itself is idle. Namespace mode relies on the PID namespace plus host cgroup
        // pids limits for fan-out control instead.
        let fork_budget = !config.namespace_isolation;
        // SAFETY: the closure only calls async-signal-safe setrlimit and setsid.
        unsafe {
            command.pre_exec(move || {
                let zero = libc::rlimit {
                    rlim_cur: 0,
                    rlim_max: 0,
                };
                libc::setrlimit(libc::RLIMIT_CORE, &zero);
                let files = libc::rlimit {
                    rlim_cur: 256,
                    rlim_max: 256,
                };
                libc::setrlimit(libc::RLIMIT_NOFILE, &files);
                if fork_budget {
                    let processes = libc::rlimit {
                        rlim_cur: 64,
                        rlim_max: 64,
                    };
                    libc::setrlimit(libc::RLIMIT_NPROC, &processes);
                }
                let size = libc::rlimit {
                    rlim_cur: file_limit,
                    rlim_max: file_limit,
                };
                libc::setrlimit(libc::RLIMIT_FSIZE, &size);
                let cpu = libc::rlimit {
                    rlim_cur: cpu_limit,
                    rlim_max: cpu_limit,
                };
                libc::setrlimit(libc::RLIMIT_CPU, &cpu);
                let memory = libc::rlimit {
                    rlim_cur: address_space,
                    rlim_max: address_space,
                };
                libc::setrlimit(libc::RLIMIT_AS, &memory);
                libc::umask(0o077);
                libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0);
                libc::setsid();
                Ok(())
            });
        }
    }
    command.spawn().map_err(|error| error.to_string())
}

async fn read_frame<R>(reader: &mut R, limit: usize) -> io::Result<Option<Vec<u8>>>
where
    R: tokio::io::AsyncBufRead + Unpin,
{
    let mut frame = Vec::new();
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            return if frame.is_empty() {
                Ok(None)
            } else {
                Ok(Some(frame))
            };
        }
        let newline = available.iter().position(|byte| *byte == b'\n');
        let take = newline.unwrap_or(available.len());
        if frame.len() + take > limit {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "frame exceeds the configured limit",
            ));
        }
        frame.extend_from_slice(&available[..take]);
        reader.consume(take + usize::from(newline.is_some()));
        if newline.is_some() {
            return Ok(Some(frame));
        }
    }
}

async fn pump_input(
    stdin: tokio::io::Stdin,
    mut child_stdin: tokio::process::ChildStdin,
    limit: usize,
) -> Result<(), String> {
    let mut reader = BufReader::new(stdin);
    loop {
        match read_frame(&mut reader, limit).await {
            Ok(Some(mut frame)) => {
                frame.push(b'\n');
                child_stdin
                    .write_all(&frame)
                    .await
                    .map_err(|error| error.to_string())?;
                child_stdin
                    .flush()
                    .await
                    .map_err(|error| error.to_string())?;
            }
            Ok(None) => return Ok(()),
            Err(error) => return Err(error.to_string()),
        }
    }
}

async fn pump_output(
    stdout: tokio::io::Stdout,
    child_stdout: tokio::process::ChildStdout,
    limit: usize,
    total_limit: usize,
) -> Result<(), String> {
    let mut reader = BufReader::new(child_stdout);
    let mut stdout = stdout;
    let mut total = 0_usize;
    loop {
        match read_frame(&mut reader, limit).await {
            Ok(Some(mut frame)) => {
                total = total.saturating_add(frame.len() + 1);
                if total > total_limit {
                    return Err("child output exceeds the configured limit".to_string());
                }
                frame.push(b'\n');
                stdout
                    .write_all(&frame)
                    .await
                    .map_err(|error| error.to_string())?;
                stdout.flush().await.map_err(|error| error.to_string())?;
            }
            Ok(None) => return Ok(()),
            Err(error) => return Err(error.to_string()),
        }
    }
}

#[tokio::main]
async fn main() {
    let config = parse();
    let mut child = match build_child(&config) {
        Ok(child) => child,
        Err(error) => {
            eprintln!("mcp_stdio_supervisor: cannot start child: {error}");
            std::process::exit(1);
        }
    };
    let stdin = child.stdin.take().expect("piped stdin");
    let stdout = child.stdout.take().expect("piped stdout");
    let mut input = tokio::spawn(pump_input(tokio::io::stdin(), stdin, config.frame_bytes));
    let output = tokio::spawn(pump_output(
        tokio::io::stdout(),
        stdout,
        config.frame_bytes,
        config.output_bytes,
    ));
    let clock = tokio::time::sleep(config.timeout);
    tokio::pin!(clock);
    let mut reason = tokio::select! {
        result = &mut input => match result {
            Ok(Ok(())) => None,
            Ok(Err(error)) => Some(format!("input relay failed: {error}")),
            Err(error) => Some(format!("input task failed: {error}")),
        },
        _status = child.wait() => None,
        _ = &mut clock => Some("child exceeded the wall-clock timeout".to_string()),
    };
    // When stdin reached EOF the child may still be flushing stdout. Give it a
    // short grace period before the kill, then drain the pipe to completion.
    if reason.is_none() {
        if tokio::time::timeout(Duration::from_secs(2), child.wait())
            .await
            .is_err()
        {
            reason = Some("child did not exit after stdin closed".to_string());
            let _ = child.kill().await;
        }
    } else {
        let _ = child.kill().await;
    }
    let _ = child.wait().await;
    if let Ok(Err(error)) = tokio::time::timeout(Duration::from_secs(2), output).await {
        eprintln!("mcp_stdio_supervisor: output relay failed: {error}");
        std::process::exit(1);
    }
    if let Some(reason) = reason {
        eprintln!("mcp_stdio_supervisor: {reason}");
        std::process::exit(1);
    }
}
