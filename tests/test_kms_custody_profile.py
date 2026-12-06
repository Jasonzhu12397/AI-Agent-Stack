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
