import os
import stat
import subprocess
from pathlib import Path

import yaml

ROOT = Path(__file__).resolve().parent.parent
SCRIPT = ROOT / "deploy" / "kms" / "bootstrap.sh"
COMPOSE = ROOT / "deploy" / "docker-compose.kms.yml"


def test_compose_profile_runs_a_local_kms_and_never_mounts_the_raw_key():
    document = yaml.safe_load(COMPOSE.read_text())
    services = document["services"]
    assert services["kms-init"]["profiles"] == ["kms"]
    assert services["kms"]["profiles"] == ["kms"]
    assert services["kms"]["entrypoint"] == ["/usr/local/bin/local-kms"]
    assert "kms_secrets:/run/kms:ro" in services["kms"]["volumes"]
    assert "kms_data:/var/lib/ai-agent-kms" in services["kms"]["volumes"]
    api_env = services["api"]["environment"]
    assert api_env["PLATFORM_SECRET_KEY_KMS_URL"] == "http://kms:8100"
    assert (
        api_env["PLATFORM_SECRET_KEY_KMS_TOKEN_FILE"] == "/run/kms/token"
    )
    assert api_env["PLATFORM_SECRET_KEY"] == ""
    assert api_env["PLATFORM_SECRET_KEY_FILE"] == ""
    assert "kms_secrets:/run/kms:ro" in services["api"]["volumes"]
    assert services["kms-rotate"]["profiles"] == ["kms-rotate"]
    assert "kms_secrets:/run/kms" in services["kms-rotate"]["volumes"]
    assert "platform_secret" not in document["volumes"]


def test_bootstrap_generates_private_hex_credentials_and_is_idempotent(tmp_path):
    environment = {
        **os.environ,
        "KMS_SECRET_DIR": str(tmp_path),
    }
    first = subprocess.run(
        ["/bin/sh", str(SCRIPT)],
        env=environment,
        text=True,
        capture_output=True,
        check=False,
    )
    assert first.returncode == 0, first.stderr
    kek = (tmp_path / "kek").read_text().strip()
    token = (tmp_path / "token").read_text().strip()
    assert len(kek) == 64 and all(ch in "0123456789abcdef" for ch in kek)
    assert len(token) == 96 and all(ch in "0123456789abcdef" for ch in token)
    assert stat.S_IMODE((tmp_path / "kek").stat().st_mode) == 0o600
    assert stat.S_IMODE((tmp_path / "token").stat().st_mode) == 0o600

    second = subprocess.run(
        ["/bin/sh", str(SCRIPT)],
        env=environment,
        text=True,
        capture_output=True,
        check=False,
    )
    assert second.returncode == 0, second.stderr
    assert (tmp_path / "kek").read_text().strip() == kek
    assert (tmp_path / "token").read_text().strip() == token


def _fake_wget(directory: Path, exit_code: int) -> None:
    script = directory / "wget"
    script.write_text(
        "#!/bin/sh\n"
        "while [ $# -gt 0 ]; do\n"
        "  if [ \"$1\" = \"-O\" ]; then shift; output=\"$1\"; fi\n"
        "  shift\n"
        "done\n"
        f"printf '%s' '{{\"rewrapped\": true}}' > \"$output\"\n"
        f"exit {exit_code}\n"
    )
    script.chmod(0o755)


def test_rotate_script_rewrites_the_kek_and_restores_on_failure(tmp_path):
    secrets = tmp_path / "secrets"
    secrets.mkdir()
    (secrets / "kek").write_text("7" * 64)
    (secrets / "token").write_text("t" * 96)
    fake_bin = tmp_path / "bin"
    fake_bin.mkdir()
    _fake_wget(fake_bin, 0)
    environment = {
        **os.environ,
        "KMS_SECRET_DIR": str(secrets),
        "KMS_URL": "http://kms:8100",
        "PATH": f"{fake_bin}:{os.environ['PATH']}",
    }
    rotate = ROOT / "deploy" / "kms" / "rotate.sh"
    first = subprocess.run(
        ["/bin/sh", str(rotate)], env=environment, text=True, capture_output=True
    )
    assert first.returncode == 0, first.stderr
    rotated = (secrets / "kek").read_text().strip()
    assert len(rotated) == 64 and rotated != "7" * 64
    assert stat.S_IMODE((secrets / "kek").stat().st_mode) == 0o600
    assert not (secrets / "kek.previous").exists()

    _fake_wget(fake_bin, 1)
    second = subprocess.run(
        ["/bin/sh", str(rotate)], env=environment, text=True, capture_output=True
    )
    assert second.returncode != 0
    assert (secrets / "kek").read_text().strip() == rotated
