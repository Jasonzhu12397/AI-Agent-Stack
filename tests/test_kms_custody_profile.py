import os
import stat
import subprocess
from pathlib import Path

import yaml

ROOT = Path(__file__).resolve().parent.parent
SCRIPT = ROOT / "deploy" / "kms" / "bootstrap.sh"
COMPOSE = ROOT / "deploy" / "docker-compose.kms.yml"


def test_compose_profile_provisions_a_read_only_secret_file():
    document = yaml.safe_load(COMPOSE.read_text())
    services = document["services"]
    assert services["vault"]["profiles"] == ["kms"]
    assert services["kms-init"]["profiles"] == ["kms"]
    assert services["kms-init"]["volumes"][1] == "platform_secret:/run/secrets"
    api_env = services["api"]["environment"]
    assert api_env["PLATFORM_SECRET_KEY_FILE"] == "/run/secrets/platform_master_key"
    assert api_env["PLATFORM_SECRET_KEY"] == ""
    assert "platform_secret:/run/secrets:ro" in services["api"]["volumes"]
    assert document["volumes"] == {"platform_secret": None}


def test_bootstrap_stages_a_private_file_atomically(tmp_path):
    vault = tmp_path / "vault"
    vault.write_text(
        """#!/bin/sh
set -eu
case "$1" in
  status) exit 0 ;;
  secrets) exit 0 ;;
  kv)
    if [ "$2" = "get" ] && [ "$3" = "-field=value" ]; then
      printf '%s\\n' 'kkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkk' 
      exit 0
    fi
    exit 0 ;;
esac
exit 0
"""
    )
    vault.chmod(0o755)
    target = tmp_path / "secrets" / "platform_master_key"
    environment = {
        **os.environ,
        "PATH": f"{tmp_path}:{os.environ['PATH']}",
        "VAULT_ADDR": "http://vault:8200",
        "VAULT_TOKEN": "test-token",
        "PLATFORM_KEY_FILE": str(target),
    }
    result = subprocess.run(
        ["/bin/sh", str(SCRIPT)],
        env=environment,
        text=True,
        capture_output=True,
        check=False,
    )
    assert result.returncode == 0, result.stderr
    assert target.read_text().rstrip("\n") == "k" * 48
    assert stat.S_IMODE(target.stat().st_mode) == 0o600
    assert list(target.parent.glob(".platform-master-key.*")) == []
