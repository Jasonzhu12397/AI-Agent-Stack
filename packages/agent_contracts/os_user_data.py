"""Render the cloud-init user-data document a Target OS boots with.

The OS image itself carries no identity. A node receives exactly one
``user-data`` document at provision time, and that document is the only place
where the admin account, the expected network links, the approved time sources
and the first-boot assertions are declared.

This module is deliberately vendor neutral. It does not copy any appliance
vendor's bootstrap scripts, it never accepts a plaintext password, and it never
rewrites the addresses that cloud-init network data already owns. The rendered
document only:

* creates one admin account from supplied SSH public keys,
* records the non-secret node identity,
* writes an approved chrony source file,
* writes the sysctl baseline,
* asserts the expected interfaces exist and applies GRO preferences,
* records a first-boot result that later diagnostics can read.

Every document starts with ``#cloud-config`` and is emitted as YAML so the
control plane can persist, diff and audit it before it reaches Ironic.
"""

from __future__ import annotations

import hashlib
import ipaddress
import json
import re
from typing import Any

import yaml

from .infra_networks import (
    InfraNetworkError,
    plan_infra_networks,
    required_host_links,
)

_USER = re.compile(r"^[a-z_][a-z0-9_-]{0,31}$")
_HOSTNAME = re.compile(r"^[a-z0-9](?:[-a-z0-9]{0,61}[a-z0-9])?$")
_SSH_KEY = re.compile(
    r"^(ssh-(rsa|ed25519)|ecdsa-sha2-nistp(256|384|521)|"
    r"sk-ssh-ed25519@openssh\.com) "
)
_PASSWORD_HASH = re.compile(
    r"^\$[0-9a-z]+\$(?:rounds=\d+\$)?[A-Za-z0-9./=+,-]{1,64}\$[A-Za-z0-9./]{8,}$"
)
_IP_FAMILIES = frozenset({"ipv4", "ipv6", "dualstack"})
_HOST_ROLES = frozenset({"control_plane", "worker", "storage"})
_MAX_KEYS = 16
_MAX_NTP = 8

FIRST_BOOT_PATH = "/usr/local/sbin/ai-agent-node-first-boot"
IDENTITY_PATH = "/etc/ai-agent-studio/node/identity.json"
STATUS_PATH = "/var/lib/ai-agent-studio/first-boot.json"
SYSCTL_PATH = "/etc/sysctl.d/99-ai-agent-node.conf"
CHRONY_PATH = "/etc/chrony/conf.d/99-ai-agent-node.conf"


class OsUserDataError(ValueError):
    def __init__(self, code: str) -> None:
        super().__init__(code)
        self.code = code


def _text(value: Any, code: str, *, maximum: int = 253) -> str:
    if not isinstance(value, str) or not value.strip():
        raise OsUserDataError(code)
    text = value.strip()
    if len(text) > maximum:
        raise OsUserDataError(code)
    return text


def _hostname(value: Any) -> str:
    text = _text(value, "OS_USER_DATA_HOSTNAME_INVALID", maximum=63).lower()
    if not _HOSTNAME.fullmatch(text):
        raise OsUserDataError("OS_USER_DATA_HOSTNAME_INVALID")
    return text


def _admin_user(value: Any) -> str:
    text = _text(value, "OS_USER_DATA_ADMIN_USER_INVALID", maximum=32)
    if not _USER.fullmatch(text) or text in {"root", "ubuntu"}:
        raise OsUserDataError("OS_USER_DATA_ADMIN_USER_INVALID")
    return text


def _ssh_keys(value: Any) -> list[str]:
    if not isinstance(value, list) or not 1 <= len(value) <= _MAX_KEYS:
        raise OsUserDataError("OS_USER_DATA_SSH_KEYS_REQUIRED")
    keys: list[str] = []
    for item in value:
        if not isinstance(item, str):
            raise OsUserDataError("OS_USER_DATA_SSH_KEY_INVALID")
        key = item.strip()
        if len(key) > 4096 or not _SSH_KEY.match(key):
            raise OsUserDataError("OS_USER_DATA_SSH_KEY_INVALID")
        if key not in keys:
            keys.append(key)
    return keys


def _password_hash(value: Any) -> str:
    if value in (None, ""):
        return ""
    if not isinstance(value, str) or len(value) > 256:
        raise OsUserDataError("OS_USER_DATA_PASSWORD_HASH_INVALID")
    # Only a crypt hash is accepted. A bare password would end up in audit
    # storage and in the seed volume, so it is rejected instead of hashed here.
    if not _PASSWORD_HASH.fullmatch(value):
        raise OsUserDataError("OS_USER_DATA_PASSWORD_HASH_INVALID")
    return value


def _ntp_sources(value: Any) -> list[str]:
    if value in (None, []):
        return []
    if not isinstance(value, list) or len(value) > _MAX_NTP:
        raise OsUserDataError("OS_USER_DATA_NTP_SOURCES_INVALID")
    sources: list[str] = []
    for item in value:
        try:
            address = ipaddress.ip_address(item)
        except (TypeError, ValueError) as exc:
            raise OsUserDataError("OS_USER_DATA_NTP_SOURCES_INVALID") from exc
        text = str(address)
        if text not in sources:
            sources.append(text)
    return sources


def _gro_overrides(value: Any) -> dict[str, bool]:
    if value in (None, {}):
        return {}
    if not isinstance(value, dict) or len(value) > 64:
        raise OsUserDataError("OS_USER_DATA_GRO_INVALID")
    result: dict[str, bool] = {}
    for interface, enabled in value.items():
        if not isinstance(interface, str) or not re.fullmatch(
            r"^[A-Za-z0-9_.:@-]{1,64}$", interface
        ):
            raise OsUserDataError("OS_USER_DATA_GRO_INVALID")
        if not isinstance(enabled, bool):
            raise OsUserDataError("OS_USER_DATA_GRO_INVALID")
        result[interface] = enabled
    return result


def _expected_links(value: Any) -> list[str]:
    if value in (None, []):
        return []
    if not isinstance(value, list) or len(value) > 128:
        raise OsUserDataError("OS_USER_DATA_NETWORK_PROFILE_INVALID")
    links: list[str] = []
    for item in value:
        if not isinstance(item, str) or not re.fullmatch(
            r"^[A-Za-z0-9_.:@-]{1,64}$", item
        ):
            raise OsUserDataError("OS_USER_DATA_NETWORK_PROFILE_INVALID")
        if item not in links:
            links.append(item)
    return links


def _network_links(network_profile: Any) -> list[str]:
    if network_profile in (None, {}):
        return []
    try:
        plan = plan_infra_networks(network_profile)
        return required_host_links(plan)
    except InfraNetworkError as exc:
        raise OsUserDataError(exc.code) from exc


def _first_boot_script() -> str:
    return f'''#!/usr/bin/python3
"""Assert the node contract declared by the OS user-data document."""

from __future__ import annotations

import ipaddress
import json
import os
import subprocess
import sys

IDENTITY = "{IDENTITY_PATH}"
STATUS = "{STATUS_PATH}"
SYSCTL = "{SYSCTL_PATH}"
CHRONY = "{CHRONY_PATH}"


def run(argv):
    try:
        return subprocess.run(
            argv, check=False, capture_output=True, text=True, timeout=30
        )
    except (OSError, subprocess.SubprocessError) as exc:
        return type("Result", (), {{"returncode": 1, "stdout": "", "stderr": str(exc)}})()


def load_identity():
    with open(IDENTITY, encoding="utf-8") as handle:
        return json.load(handle)


def link_names():
    result = run(["ip", "-json", "link", "show"])
    if result.returncode != 0:
        return set()
    try:
        return {{item.get("ifname") for item in json.loads(result.stdout)}}
    except (TypeError, ValueError):
        return set()


def apply_sysctl():
    if not os.path.isfile(SYSCTL):
        return []
    result = run(["sysctl", "--system"])
    return [] if result.returncode == 0 else ["SYSCTL_APPLY_FAILED"]


def apply_gro(gro):
    failures = []
    for interface, enabled in gro.items():
        value = "on" if enabled else "off"
        result = run(["ethtool", "-K", interface, "gro", value])
        if result.returncode != 0:
            failures.append("GRO_FAILED:" + interface)
    return failures


def configure_hosts(hostname):
    line = "127.0.1.1\\t" + hostname
    path = "/etc/hosts"
    try:
        with open(path, encoding="utf-8") as handle:
            lines = handle.read().splitlines()
    except OSError:
        return ["ETC_HOSTS_READ_FAILED"]
    kept = [item for item in lines if not item.startswith("127.0.1.1")]
    kept.append(line)
    try:
        with open(path, "w", encoding="utf-8") as handle:
            handle.write("\\n".join(kept) + "\\n")
    except OSError:
        return ["ETC_HOSTS_WRITE_FAILED"]
    return []


def main():
    failures = []
    identity = load_identity()
    hostname = identity["hostname"]
    failures.extend(configure_hosts(hostname))
    failures.extend(apply_sysctl())
    expected = identity.get("expected_links") or []
    if expected:
        present = link_names()
        for link in expected:
            if link not in present:
                failures.append("LINK_MISSING:" + link)
    failures.extend(apply_gro(identity.get("gro") or {{}}))
    status = {{
        "hostname": hostname,
        "host_role": identity.get("host_role"),
        "expected_links": expected,
        "failures": failures,
        "status": "failed" if failures else "ready",
    }}
    os.makedirs(os.path.dirname(STATUS), exist_ok=True)
    with open(STATUS, "w", encoding="utf-8") as handle:
        json.dump(status, handle, indent=2, sort_keys=True)
        handle.write("\\n")
    if failures:
        print("OS_USER_DATA_FIRST_BOOT_FAILED:" + ",".join(failures))
        return 1
    print("OS_USER_DATA_FIRST_BOOT_READY")
    return 0


if __name__ == "__main__":
    sys.exit(main())
'''


def _sysctl_lines(ip_family: str) -> str:
    lines = [
        "net.ipv4.ip_forward=1",
        "net.bridge.bridge-nf-call-iptables=1",
        "net.bridge.bridge-nf-call-ip6tables=1",
    ]
    if ip_family in {"ipv6", "dualstack"}:
        lines.append("net.ipv6.conf.all.forwarding=1")
    return "\n".join(lines) + "\n"


def _chrony_lines(sources: list[str]) -> str:
    lines = ["# Managed by AI-Agent-Stack OS user-data. Do not edit by hand."]
    for source in sources:
        lines.append(f"server {source} iburst")
    lines.append("driftfile /var/lib/chrony/ai-agent-drift")
    return "\n".join(lines) + "\n"


def render_user_data(payload: Any) -> dict[str, Any]:
    """Return the rendered document plus the non-secret facts used to build it."""

    if not isinstance(payload, dict):
        raise OsUserDataError("OS_USER_DATA_PAYLOAD_INVALID")
    hostname = _hostname(payload.get("hostname"))
    host_role = payload.get("host_role", "worker")
    if host_role not in _HOST_ROLES:
        raise OsUserDataError("OS_USER_DATA_HOST_ROLE_INVALID")
    admin_user = _admin_user(payload.get("admin_user", "aiagent"))
    ssh_keys = _ssh_keys(payload.get("ssh_authorized_keys"))
    password_hash = _password_hash(payload.get("password_hash"))
    ip_family = payload.get("ip_family", "ipv4")
    if ip_family not in _IP_FAMILIES:
        raise OsUserDataError("OS_USER_DATA_IP_FAMILY_INVALID")
    ntp_sources = _ntp_sources(payload.get("ntp_sources"))
    gro = _gro_overrides(payload.get("gro"))
    expected_links = _expected_links(payload.get("expected_links"))
    profile_links = _network_links(payload.get("network_profile"))
    for link in profile_links:
        if link not in expected_links:
            expected_links.append(link)

    identity = {
        "hostname": hostname,
        "host_role": host_role,
        "ip_family": ip_family,
        "admin_user": admin_user,
        "expected_links": expected_links,
        "gro": gro,
        "ntp_sources": ntp_sources,
    }
    user: dict[str, Any] = {
        "name": admin_user,
        "gecos": "AI Agent Stack node administrator",
        "groups": ["adm", "systemd-journal"],
        "shell": "/bin/bash",
        "sudo": "ALL=(ALL) NOPASSWD:ALL",
        "ssh_authorized_keys": ssh_keys,
    }
    if password_hash:
        user["passwd"] = password_hash
        user["lock_passwd"] = False
    else:
        user["lock_passwd"] = True

    document: dict[str, Any] = {
        "hostname": hostname,
        "preserve_hostname": False,
        "growpart": {"mode": "off"},
        "users": [user],
        # Never bake identity into the image; this document is the only source.
        "write_files": [
            {
                "path": IDENTITY_PATH,
                "owner": "root:root",
                "permissions": "0644",
                "content": json.dumps(identity, indent=2, sort_keys=True) + "\n",
            },
            {
                "path": SYSCTL_PATH,
                "owner": "root:root",
                "permissions": "0644",
                "content": _sysctl_lines(ip_family),
            },
            {
                "path": FIRST_BOOT_PATH,
                "owner": "root:root",
                "permissions": "0755",
                "content": _first_boot_script(),
            },
        ],
        "runcmd": [["python3", FIRST_BOOT_PATH]],
        "final_message": f"AI Agent Stack node {hostname} finished cloud-init",
    }
    if ntp_sources:
        document["write_files"].append(
            {
                "path": CHRONY_PATH,
                "owner": "root:root",
                "permissions": "0644",
                "content": _chrony_lines(ntp_sources),
            }
        )
    text = "#cloud-config\n" + yaml.safe_dump(
        document, sort_keys=False, default_flow_style=False
    )
    if "REPLACE_WITH" in text:
        raise OsUserDataError("OS_USER_DATA_PLACEHOLDER_UNRESOLVED")
    return {
        "content": text,
        "sha256": hashlib.sha256(text.encode("utf-8")).hexdigest(),
        "hostname": hostname,
        "host_role": host_role,
        "admin_user": admin_user,
        "expected_links": expected_links,
        "ntp_sources": ntp_sources,
        "ip_family": ip_family,
        "side_effects": False,
    }
