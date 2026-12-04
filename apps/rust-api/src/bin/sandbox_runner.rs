//! Minimal Linux sandbox executor for workflow `code` nodes.
//!
//! Isolation is built from a private user, mount, PID, network, IPC and UTS
//! namespace. The child chroots into a fresh directory that only bind-mounts
//! the read-only language runtime (`/usr`, `/bin`, `/lib`, `/lib64`) plus a
//! handful of `/etc` files. No host home, workspace, device tree or network is
//! visible. User code may only write inside `/work`, which is removed after the
//! process exits. This binary fails closed when namespaces are unavailable.

#[cfg(target_os = "linux")]
fn main() {
    if let Err(error) = linux::run() {
        eprintln!("{error}");
        std::process::exit(2);
    }
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("sandbox runner requires Linux namespaces");
    std::process::exit(2);
}

#[cfg(target_os = "linux")]
mod linux {
    use std::ffi::CString;
    use std::fs;
    use std::io::Read;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    use serde::Deserialize;
    use serde_json::json;

    #[derive(Deserialize)]
    struct Request {
        language: String,
        source: String,
        #[serde(default = "default_timeout")]
        timeout_seconds: u64,
    }

    fn default_timeout() -> u64 {
        10
    }

    pub fn run() -> Result<(), String> {
        let args: Vec<String> = std::env::args().collect();
        if args.iter().any(|arg| arg == "--inside") {
            return run_inside(&args[0], &args);
        }
        let mut input = String::new();
        std::io::stdin()
            .read_to_string(&mut input)
            .map_err(|error| format!("cannot read request: {error}"))?;
        let request: Request =
            serde_json::from_str(&input).map_err(|error| format!("invalid request: {error}"))?;
        if !matches!(request.language.as_str(), "python" | "shell") {
            return Err("language must be python or shell".into());
        }
        if request.source.len() > 32_768 {
            return Err("source exceeds 32 KiB".into());
        }
        if !(1..=30).contains(&request.timeout_seconds) {
            return Err("timeout_seconds must be 1-30".into());
        }
        cleanup_stale();
        let root = std::env::temp_dir().join(format!(
            "wf-sandbox-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4().simple()
        ));
        fs::create_dir_all(&root).map_err(|error| format!("rootfs: {error}"))?;
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700))
            .map_err(|error| format!("rootfs permissions: {error}"))?;
        prepare_rootfs(&root, &request)?;
        let status = enter_namespaces(&args[0], &root, &request);
        let result = match status {
            Ok(status) => {
                let exit_code = status.code().unwrap_or(2);
                json!({
                    "exit_code": exit_code,
                    "timed_out": false,
                    "stdout": read_limited(&root.join("work/stdout")),
                    "stderr": read_limited(&root.join("work/stderr")),
                })
            }
            Err(error) => {
                let _ = fs::remove_dir_all(&root);
                return Err(error);
            }
        };
        let _ = fs::remove_dir_all(&root);
        println!("{result}");
        Ok(())
    }

    fn run_inside(_executable: &str, args: &[String]) -> Result<(), String> {
        let root = args
            .iter()
            .position(|arg| arg == "--inside")
            .and_then(|index| args.get(index + 1))
            .ok_or_else(|| "missing sandbox root".to_string())?;
        let language = args
            .get(args.iter().position(|arg| arg == "--inside").unwrap_or(0) + 2)
            .map(String::as_str)
            .unwrap_or("shell");
        mount_runtime(Path::new(root))?;
        unsafe {
            libc::mount(
                CString::new("none").unwrap().as_ptr(),
                CString::new("/").unwrap().as_ptr(),
                std::ptr::null(),
                libc::MS_REC | libc::MS_PRIVATE,
                std::ptr::null(),
            );
            if libc::chroot(CString::new(root.as_bytes()).unwrap().as_ptr()) != 0 {
                return Err(format!(
                    "SANDBOX_UNAVAILABLE: chroot failed: {}",
                    std::io::Error::last_os_error()
                ));
            }
            libc::chdir(CString::new("/work").unwrap().as_ptr());
            libc::sethostname(CString::new("workflow-sandbox").unwrap().as_ptr(), 16);
            set_limits(10);
            redirect(1, "/work/stdout");
            redirect(2, "/work/stderr");
            let program = if language == "python" {
                "/usr/bin/python3"
            } else {
                "/bin/sh"
            };
            let argument = if language == "python" {
                "main.py"
            } else {
                "main.sh"
            };
            let program = CString::new(program).unwrap();
            let argument = CString::new(argument).unwrap();
            libc::execl(
                program.as_ptr(),
                program.as_ptr(),
                argument.as_ptr(),
                std::ptr::null::<u8>(),
            );
            libc::_exit(127);
        }
    }

    fn enter_namespaces(
        executable: &str,
        root: &Path,
        request: &Request,
    ) -> Result<std::process::ExitStatus, String> {
        let unshare = if Path::new("/usr/bin/unshare").exists() {
            "/usr/bin/unshare"
        } else if Path::new("/bin/unshare").exists() {
            "/bin/unshare"
        } else {
            return Err("SANDBOX_UNAVAILABLE: unshare is not installed".into());
        };
        let mut child = std::process::Command::new(unshare)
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
                executable,
                "--inside",
                root.to_string_lossy().as_ref(),
                request.language.as_str(),
            ])
            .spawn()
            .map_err(|error| format!("SANDBOX_UNAVAILABLE: {error}"))?;
        let deadline =
            std::time::Instant::now() + std::time::Duration::from_secs(request.timeout_seconds + 3);
        loop {
            match child.try_wait() {
                Ok(Some(status)) => return Ok(status),
                Ok(None) if std::time::Instant::now() >= deadline => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!(
                        "SANDBOX_TIMEOUT: sandbox did not exit within {} seconds",
                        request.timeout_seconds
                    ));
                }
                Ok(None) => std::thread::sleep(std::time::Duration::from_millis(20)),
                Err(error) => return Err(format!("SANDBOX_UNAVAILABLE: {error}")),
            }
        }
    }

    fn read_limited(path: &Path) -> String {
        let Ok(mut file) = fs::File::open(path) else {
            return String::new();
        };
        let mut bytes = Vec::new();
        let _ = std::io::Read::by_ref(&mut file)
            .take(65_536)
            .read_to_end(&mut bytes);
        String::from_utf8_lossy(&bytes).to_string()
    }

    fn cleanup_stale() {
        let temp = std::env::temp_dir();
        let Ok(entries) = fs::read_dir(temp) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            if !name.starts_with("wf-sandbox-") {
                continue;
            }
            if let Ok(metadata) = entry.metadata() {
                if let Ok(modified) = metadata.modified() {
                    if modified
                        .elapsed()
                        .map(|age| age.as_secs() > 3600)
                        .unwrap_or(false)
                    {
                        let _ = fs::remove_dir_all(entry.path());
                    }
                }
            }
        }
    }

    fn set_limits(timeout_seconds: u64) {
        unsafe {
            libc::setrlimit(
                libc::RLIMIT_CPU,
                &libc::rlimit {
                    rlim_cur: timeout_seconds,
                    rlim_max: timeout_seconds + 1,
                },
            );
            libc::setrlimit(
                libc::RLIMIT_AS,
                &libc::rlimit {
                    rlim_cur: 256 * 1024 * 1024,
                    rlim_max: 256 * 1024 * 1024,
                },
            );
            libc::setrlimit(
                libc::RLIMIT_FSIZE,
                &libc::rlimit {
                    rlim_cur: 1024 * 1024,
                    rlim_max: 1024 * 1024,
                },
            );
            libc::setrlimit(
                libc::RLIMIT_NPROC,
                &libc::rlimit {
                    rlim_cur: 32,
                    rlim_max: 32,
                },
            );
            libc::setrlimit(
                libc::RLIMIT_NOFILE,
                &libc::rlimit {
                    rlim_cur: 64,
                    rlim_max: 64,
                },
            );
            libc::setrlimit(
                libc::RLIMIT_CORE,
                &libc::rlimit {
                    rlim_cur: 0,
                    rlim_max: 0,
                },
            );
        }
    }

    fn prepare_rootfs(root: &Path, request: &Request) -> Result<(), String> {
        for directory in ["bin", "lib", "lib64", "usr", "etc", "tmp", "work", "dev"] {
            fs::create_dir_all(root.join(directory)).map_err(|error| error.to_string())?;
        }
        // Runtime bind mounts are performed inside the private mount namespace.
        for source in [
            "/etc/ld.so.cache",
            "/etc/passwd",
            "/etc/group",
            "/etc/nsswitch.conf",
            "/etc/hosts",
        ] {
            if let Some(name) = Path::new(source)
                .file_name()
                .and_then(|value| value.to_str())
            {
                if Path::new(source).exists() {
                    let _ = fs::copy(source, root.join("etc").join(name));
                }
            }
        }
        let (name, body) = match request.language.as_str() {
            "python" => ("main.py", request.source.as_str()),
            _ => ("main.sh", request.source.as_str()),
        };
        fs::write(root.join("work").join(name), body).map_err(|error| error.to_string())
    }

    fn mount_runtime(root: &Path) -> Result<(), String> {
        for source in ["/usr", "/bin", "/lib", "/lib64"] {
            let Some(name) = Path::new(source)
                .file_name()
                .and_then(|value| value.to_str())
            else {
                continue;
            };
            if Path::new(source).exists() {
                bind_readonly(source, &root.join(name))?;
            }
        }
        for device in ["/dev/null", "/dev/urandom", "/dev/random"] {
            let Some(name) = Path::new(device)
                .file_name()
                .and_then(|value| value.to_str())
            else {
                continue;
            };
            if Path::new(device).exists() {
                let target = root.join("dev").join(name);
                if !target.exists() {
                    fs::File::create(&target).map_err(|error| error.to_string())?;
                }
                bind_device(device, &target)?;
            }
        }
        Ok(())
    }

    fn bind_device(source: &str, target: &Path) -> Result<(), String> {
        let source = CString::new(source).map_err(|error| error.to_string())?;
        let target =
            CString::new(target.to_string_lossy().as_bytes()).map_err(|error| error.to_string())?;
        unsafe {
            if libc::mount(
                source.as_ptr(),
                target.as_ptr(),
                std::ptr::null(),
                libc::MS_BIND,
                std::ptr::null(),
            ) != 0
            {
                return Err(format!(
                    "SANDBOX_UNAVAILABLE: bind {} failed: {}",
                    source.to_string_lossy(),
                    std::io::Error::last_os_error()
                ));
            }
        }
        Ok(())
    }

    fn bind_readonly(source: &str, target: &Path) -> Result<(), String> {
        let source = CString::new(source).map_err(|error| error.to_string())?;
        let target =
            CString::new(target.to_string_lossy().as_bytes()).map_err(|error| error.to_string())?;
        unsafe {
            if libc::mount(
                source.as_ptr(),
                target.as_ptr(),
                std::ptr::null(),
                libc::MS_BIND,
                std::ptr::null(),
            ) != 0
            {
                return Err(format!(
                    "SANDBOX_UNAVAILABLE: bind {} failed: {}",
                    source.to_string_lossy(),
                    std::io::Error::last_os_error()
                ));
            }
            if libc::mount(
                std::ptr::null(),
                target.as_ptr(),
                std::ptr::null(),
                libc::MS_BIND | libc::MS_REMOUNT | libc::MS_RDONLY,
                std::ptr::null(),
            ) != 0
            {
                return Err(format!(
                    "SANDBOX_UNAVAILABLE: read-only remount {} failed: {}",
                    target.to_string_lossy(),
                    std::io::Error::last_os_error()
                ));
            }
        }
        Ok(())
    }

    unsafe fn redirect(fd: i32, path: &str) {
        let path = CString::new(path).unwrap();
        let opened = libc::open(
            path.as_ptr(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC,
            0o600,
        );
        if opened >= 0 {
            libc::dup2(opened, fd);
            libc::close(opened);
        }
    }
}
