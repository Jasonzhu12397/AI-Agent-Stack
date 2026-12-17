"""Real SSH execution for the DC Gateway side of the Network Fabric.

The Kubernetes side runs MetalLB and FRR-K8s. The switch side is a separate
device: this module renders the vendor configuration, logs in over SSH, applies
it, and reads back the BGP sessions. Credentials never live in the command
payload; `management.credential_ref` points at an environment variable or a
file, and the SSH host key must be pinned by SHA-256 fingerprint.
"""

from __future__ import annotations

import hashlib
import hmac
import io
import json
import os
import re
import time
from collections.abc import Callable, Mapping
from typing import Any

from packages.agent_contracts.network_fabric import (
    NetworkFabricError,
    plan_network_fabric,
    render_switch_bgp_config,
)

FRR_VENDORS = ("sonic", "cumulus", "frr")
CISCO_VENDORS = ("cisco_ios", "cisco_ios_xr")
MAX_SECRET_BYTES = 16384
PROMPT_ERRORS = (
    "% invalid",
    "% error",
    "syntax error",
    "command not found",
    "unknown command",
    "invalid command",
)


class SwitchFabricError(RuntimeError):
    def __init__(self, code: str, side_effects: bool = False) -> None:
        super().__init__(code)
        self.code = code
        self.side_effects = side_effects


def _resolve_ref(reference: str, environ: Mapping[str, str] | None) -> str:
    source = os.environ if environ is None else environ
    if reference.startswith("env:"):
        name = reference[4:]
        value = source.get(name, "")
        if not value:
            raise SwitchFabricError("NETWORK_FABRIC_SWITCH_CREDENTIAL_UNAVAILABLE")
        return value
    path = reference[5:]
    try:
        if os.path.getsize(path) > MAX_SECRET_BYTES:
            raise SwitchFabricError("NETWORK_FABRIC_SWITCH_CREDENTIAL_TOO_LARGE")
        with open(path, encoding="utf-8") as handle:
            value = handle.read(MAX_SECRET_BYTES).strip()
    except OSError as exc:
        raise SwitchFabricError("NETWORK_FABRIC_SWITCH_CREDENTIAL_UNAVAILABLE") from exc
    if not value:
        raise SwitchFabricError("NETWORK_FABRIC_SWITCH_CREDENTIAL_UNAVAILABLE")
    return value


def _resolve_key_path(reference: str, environ: Mapping[str, str] | None) -> str:
    source = os.environ if environ is None else environ
    if reference.startswith("env:"):
        path = source.get(reference[4:], "")
    else:
        path = reference[5:]
    if not path or not os.path.isfile(path):
        raise SwitchFabricError("NETWORK_FABRIC_SWITCH_KEY_UNAVAILABLE")
    return path


def _default_client_factory(
    management: Mapping[str, Any],
    password: str,
    private_key_path: str | None,
) -> Any:
    import paramiko

    expected = str(management["host_key_sha256"])

    class _PinnedHostKey(paramiko.MissingHostKeyPolicy):
        def missing_host_key(self, client: Any, hostname: str, key: Any) -> None:
            digest = hashlib.sha256(key.asbytes()).hexdigest()
            if not hmac.compare_digest(digest, expected):
                raise paramiko.SSHException("NETWORK_FABRIC_SWITCH_HOST_KEY_MISMATCH")

    client = paramiko.SSHClient()
    client.set_missing_host_key_policy(_PinnedHostKey())
    try:
        client.connect(
            hostname=str(management["host"]),
            port=int(management["port"]),
            username=str(management["username"]),
            password=None if private_key_path else password,
            key_filename=private_key_path,
            passphrase=password if private_key_path else None,
            timeout=float(management["connect_timeout"]),
            banner_timeout=float(management["connect_timeout"]),
            auth_timeout=float(management["connect_timeout"]),
            look_for_keys=False,
            allow_agent=False,
        )
    except Exception as exc:
        message = str(exc)
        if "HOST_KEY_MISMATCH" in message:
            raise SwitchFabricError("NETWORK_FABRIC_SWITCH_HOST_KEY_MISMATCH") from exc
        raise SwitchFabricError("NETWORK_FABRIC_SWITCH_SSH_CONNECT_FAILED") from exc
    return client


def switch_config_commands(plan: dict[str, Any]) -> list[str]:
    """Render an ordered, reviewable command list for interactive Cisco CLI."""

    switch = plan["switch_bgp"]
    if switch["vendor"] == "cisco_ios":
        commands = ["configure terminal", f"router bgp {switch['local_asn']}"]
        commands.append(f" bgp router-id {switch['router_id']}")
        for neighbor in switch["neighbors"]:
            commands += [
                f" neighbor {neighbor['peer_ip']} remote-as {neighbor['peer_asn']}",
                f" neighbor {neighbor['peer_ip']} description {neighbor['name']}",
                f" neighbor {neighbor['peer_ip']} update-source {neighbor['local_ip']}",
            ]
        commands += [" address-family ipv4 unicast"]
        for neighbor in switch["neighbors"]:
            commands.append(f"  neighbor {neighbor['peer_ip']} activate")
        commands += [" exit-address-family", "end", "write memory"]
        return commands
    if switch["vendor"] == "cisco_ios_xr":
        commands = ["configure terminal", f"router bgp {switch['local_asn']}"]
        commands.append(f" bgp router-id {switch['router_id']}")
        for neighbor in switch["neighbors"]:
            commands += [
                f" neighbor {neighbor['peer_ip']} remote-as {neighbor['peer_asn']}",
                f" neighbor {neighbor['peer_ip']} description {neighbor['name']}",
                f" neighbor {neighbor['peer_ip']} update-source {neighbor['local_ip']}",
            ]
        commands += [" address-family ipv4 unicast"]
        for neighbor in switch["neighbors"]:
            commands.append(f"  neighbor {neighbor['peer_ip']} activate")
        commands += [" exit-address-family", "commit", "end"]
        return commands
    raise SwitchFabricError("NETWORK_FABRIC_SWITCH_ADAPTER_UNSUPPORTED")


def _exec(client: Any, command: str, timeout: float) -> str:
    stdin, stdout, stderr = client.exec_command(command, timeout=timeout)
    output = stdout.read().decode("utf-8", "replace")
    error = stderr.read().decode("utf-8", "replace").strip()
    status = stdout.channel.recv_exit_status()
    if status != 0:
        detail = error or output.strip()
        raise SwitchFabricError(f"NETWORK_FABRIC_SWITCH_COMMAND_FAILED: {detail[:300]}")
    return output


def _frr_summary(output: str) -> tuple[list[dict[str, Any]], str]:
    try:
        document = json.loads(output)
    except (TypeError, ValueError):
        return [], "NETWORK_FABRIC_SWITCH_BGP_SUMMARY_NOT_JSON"
    sessions: list[dict[str, Any]] = []
    peers = (
        document.get("ipv4Unicast", {}).get("peers", {})
        if isinstance(document.get("ipv4Unicast"), dict)
        else {}
    )
    if isinstance(peers, dict):
        for address, detail in peers.items():
            if not isinstance(detail, dict):
                continue
            state = detail.get("state") or detail.get("peerState") or "unknown"
            sessions.append({"peer": address, "state": str(state)})
    if not sessions:
        return [], "NETWORK_FABRIC_SWITCH_BGP_SUMMARY_UNPARSED"
    return sessions, ""


def _read_shell_until_prompt(shell: Any, timeout: float) -> str:
    deadline = time.monotonic() + timeout
    buffer = ""
    while time.monotonic() < deadline:
        if not shell.recv_ready():
            time.sleep(0.05)
            continue
        chunk = shell.recv(65535).decode("utf-8", "replace")
        buffer += chunk
        stripped = buffer.rstrip()
        if stripped.endswith(">") or stripped.endswith("#"):
            return buffer
    raise SwitchFabricError("NETWORK_FABRIC_SWITCH_COMMAND_TIMEOUT")


def _interactive_apply(client: Any, commands: list[str], timeout: float) -> str:
    shell = client.invoke_shell()
    shell.settimeout(timeout)
    transcript = _read_shell_until_prompt(shell, timeout)
    for command in commands:
        shell.send(command + "\n")
        response = _read_shell_until_prompt(shell, timeout)
        transcript += response
        lowered = response.lower()
        if any(marker in lowered for marker in PROMPT_ERRORS):
            shell.close()
            raise SwitchFabricError("NETWORK_FABRIC_SWITCH_CONFIG_REJECTED")
    shell.close()
    return transcript


def _parse_text_summary(output: str) -> tuple[list[dict[str, Any]], str]:
    sessions: list[dict[str, Any]] = []
    lines = output.splitlines()
    for index, line in enumerate(lines):
        match = re.search(r"(\d{1,3}(?:\.\d{1,3}){3})", line)
        if not match:
            continue
        peer = match.group(1)
        window = " ".join(lines[index : index + 2])
        state = "established" if "established" in window.lower() else "unknown"
        sessions.append({"peer": peer, "state": state})
    if not sessions:
        return [], "NETWORK_FABRIC_SWITCH_BGP_SUMMARY_UNPARSED"
    return sessions, ""


def _apply_frr(client: Any, plan: dict[str, Any], management: Mapping[str, Any]) -> None:
    timeout = float(management["command_timeout"])
    config = render_switch_bgp_config(plan)
    digest = hashlib.sha256(config.encode("utf-8")).hexdigest()
    remote = f"/tmp/network-fabric-{digest[:16]}.conf"
    sftp = client.open_sftp()
    try:
        sftp.putfo(io.BytesIO(config.encode("utf-8")), remote)
    finally:
        sftp.close()
    sudo = "sudo -n " if management["privilege"] == "sudo" else ""
    try:
        _exec(client, f"{sudo}vtysh -f {remote}", timeout)
        _exec(client, f'{sudo}vtysh -c "write"', timeout)
    finally:
        try:
            _exec(client, f"rm -f {remote}", timeout)
        except SwitchFabricError:
            pass


def _verify_frr(client: Any, management: Mapping[str, Any]) -> tuple[list[dict[str, Any]], str]:
    sudo = "sudo -n " if management["privilege"] == "sudo" else ""
    output = _exec(
        client,
        f'{sudo}vtysh -c "show bgp summary json"',
        float(management["command_timeout"]),
    )
    return _frr_summary(output)


def _apply_interactive(client: Any, plan: dict[str, Any], management: Mapping[str, Any]) -> None:
    _interactive_apply(client, switch_config_commands(plan), float(management["command_timeout"]))


def _verify_interactive(
    client: Any, management: Mapping[str, Any]
) -> tuple[list[dict[str, Any]], str]:
    timeout = float(management["command_timeout"])
    shell = client.invoke_shell()
    shell.settimeout(timeout)
    _read_shell_until_prompt(shell, timeout)
    shell.send("show bgp ipv4 unicast summary\n")
    output = _read_shell_until_prompt(shell, timeout)
    shell.close()
    return _parse_text_summary(output)


def apply_switch_bgp(
    value: Any,
    *,
    mode: str = "apply",
    deployment_id: str,
    change_approval_id: str | None = None,
    environ: Mapping[str, str] | None = None,
    client_factory: Callable[[Mapping[str, Any], str, str | None], Any] | None = None,
) -> dict[str, Any]:
    """Log in to the switch, apply BGP and read back sessions."""

    if mode not in ("apply", "status"):
        raise SwitchFabricError("NETWORK_FABRIC_SWITCH_MODE_INVALID")
    if not deployment_id or not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._-]{0,127}", deployment_id):
        raise SwitchFabricError("NETWORK_FABRIC_DEPLOYMENT_ID_INVALID")
    try:
        plan = plan_network_fabric(value)
    except NetworkFabricError as exc:
        raise SwitchFabricError(str(exc)) from exc
    switch = plan.get("switch_bgp") or {}
    if not switch.get("enabled"):
        raise SwitchFabricError("NETWORK_FABRIC_SWITCH_BGP_REQUIRED")
    management = switch.get("management")
    if not isinstance(management, dict):
        raise SwitchFabricError("NETWORK_FABRIC_SWITCH_MANAGEMENT_REQUIRED")
    if mode == "apply" and not (change_approval_id or "").strip():
        raise SwitchFabricError("NETWORK_FABRIC_CHANGE_APPROVAL_REQUIRED")
    if switch["vendor"] not in FRR_VENDORS + CISCO_VENDORS:
        raise SwitchFabricError("NETWORK_FABRIC_SWITCH_VENDOR_UNSUPPORTED")

    password = _resolve_ref(str(management["credential_ref"]), environ)
    private_key_path = None
    if management.get("private_key_ref"):
        private_key_path = _resolve_key_path(str(management["private_key_ref"]), environ)
    factory = client_factory or _default_client_factory
    client = factory(management, password, private_key_path)

    side_effects = False
    try:
        if mode == "apply":
            if switch["vendor"] in FRR_VENDORS:
                _apply_frr(client, plan, management)
            else:
                _apply_interactive(client, plan, management)
            side_effects = True
        if switch["vendor"] in FRR_VENDORS:
            sessions, observation_error = _verify_frr(client, management)
        else:
            sessions, observation_error = _verify_interactive(client, management)
    finally:
        try:
            client.close()
        except Exception:
            pass

    established = {
        session["peer"]
        for session in sessions
        if session["state"].lower() in ("established", "estab")
    }
    expected = [neighbor["peer_ip"] for neighbor in switch["neighbors"]]
    missing = [address for address in expected if address not in established]
    verified = bool(expected) and not missing and not observation_error
    config_text = (
        render_switch_bgp_config(plan)
        if switch["vendor"] in FRR_VENDORS
        else "\n".join(switch_config_commands(plan)) + "\n"
    )
    return {
        "switch_bgp_mode": mode,
        "switch_bgp_deployment_id": deployment_id,
        "switch_bgp_change_approval_id": (change_approval_id or "").strip() or None,
        "switch_bgp_vendor": switch["vendor"],
        "switch_bgp_management": {
            "host": management["host"],
            "port": management["port"],
            "username": management["username"],
        },
        "switch_bgp_config_sha256": hashlib.sha256(config_text.encode("utf-8")).hexdigest(),
        "switch_bgp_sessions": sessions,
        "switch_bgp_missing_peers": missing,
        "switch_bgp_observation_error": observation_error,
        "switch_bgp_verified": verified,
        "switch_bgp_gate_ready": verified,
        "side_effects": side_effects,
    }
