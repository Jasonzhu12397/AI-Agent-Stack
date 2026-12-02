"""Prepare a Codespace for the native Rust console.

Installs the Python tooling used by the development agents, builds the Vue
console, and compiles the Rust API. Every step is idempotent.
"""

from __future__ import annotations

import os
import shutil
import subprocess
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO_ROOT = HERE.parent
RUST_API = REPO_ROOT / "apps" / "rust-api"
WEB_STUDIO = REPO_ROOT / "apps" / "web-studio"
DATA_DIR = REPO_ROOT / ".devdata"
LOG_PATH = DATA_DIR / "bootstrap.log"


def log(message: str) -> None:
    DATA_DIR.mkdir(parents=True, exist_ok=True)
    stamp = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())
    line = f"{stamp} {message}"
    print(line, flush=True)
    with LOG_PATH.open("a") as handle:
        handle.write(line + "\n")


def run(command: list[str], *, cwd: Path, env: dict | None = None) -> None:
    log("+ " + " ".join(command))
    subprocess.run(command, cwd=str(cwd), env={**os.environ, **(env or {})}, check=True)


def install_python() -> None:
    run([sys.executable, "-m", "pip", "install", "--upgrade", "pip"], cwd=REPO_ROOT)
    run([sys.executable, "-m", "pip", "install", "-e", ".[dev]"], cwd=REPO_ROOT)


def install_frontend() -> None:
    npm = shutil.which("npm")
    if npm is None:
        raise RuntimeError("npm is missing; the node feature did not install")
    run([npm, "install", "--no-audit", "--no-fund"], cwd=WEB_STUDIO)


def build_console() -> None:
    npm = shutil.which("npm")
    if npm is None:
        raise RuntimeError("npm is missing; the node feature did not install")
    run([npm, "exec", "--", "vite", "build"], cwd=WEB_STUDIO)


def cargo_binary() -> str | None:
    found = shutil.which("cargo")
    if found:
        return found
    for candidate in (Path.home() / ".cargo" / "bin" / "cargo", Path("/usr/local/cargo/bin/cargo")):
        if candidate.exists():
            return str(candidate)
    return None


def persist_cargo_path(cargo: str) -> None:
    """Plain shells skip the devcontainer environment, so record the bin dir."""
    marker = "# ai-agent-stack: cargo bin"
    directory = str(Path(cargo).parent)
    for rc in (Path.home() / ".bashrc", Path.home() / ".profile"):
        try:
            text = rc.read_text() if rc.exists() else ""
            if marker in text:
                continue
            with rc.open("a") as handle:
                handle.write(f'\nexport PATH="{directory}:$PATH" {marker}\n')
        except OSError as error:
            log(f"could not update {rc}: {error}")


def ensure_rust() -> str:
    """The image ships no Rust toolchain, so a fresh codespace installs one."""
    cargo = cargo_binary()
    if cargo:
        return cargo
    curl = shutil.which("curl")
    if curl is None:
        raise RuntimeError("curl is missing; cannot download the Rust toolchain")
    script = DATA_DIR / "rustup-init.sh"
    DATA_DIR.mkdir(parents=True, exist_ok=True)
    run(
        [
            curl,
            "--proto",
            "=https",
            "--tlsv1.2",
            "-sSf",
            "https://sh.rustup.rs",
            "-o",
            str(script),
        ],
        cwd=REPO_ROOT,
    )
    run(
        [
            "sh",
            str(script),
            "-y",
            "--profile",
            "minimal",
            "--component",
            "rustfmt",
            "--component",
            "clippy",
        ],
        cwd=REPO_ROOT,
        env={"RUSTUP_INIT_SKIP_PATH_CHECK": "yes"},
    )
    cargo = cargo_binary()
    if cargo is None:
        raise RuntimeError("rustup finished but cargo is still missing from PATH")
    persist_cargo_path(cargo)
    return cargo


def build_api() -> None:
    cargo = ensure_rust()
    run(
        [cargo, "build", "--locked"],
        cwd=RUST_API,
        env={
            "PATH": f"{Path(cargo).parent}:{os.environ.get('PATH', '')}",
            "CARGO_BUILD_JOBS": os.getenv("CARGO_BUILD_JOBS", "2"),
            "CARGO_NET_RETRY": "5",
        },
    )


def main() -> None:
    install_python()
    install_frontend()
    build_console()
    build_api()
    log("codespace prepared: run `python3 .devcontainer/start.py` to serve the console")


if __name__ == "__main__":
    main()
