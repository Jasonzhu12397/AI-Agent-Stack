"""Real switch execution for the DC Gateway side of the Network Fabric.

The Kubernetes side runs MetalLB and FRR-K8s. The switch side is a separate
device. This module renders the vendor BGP configuration and applies it over
one of three management transports:

* ``ssh`` — pinned-host-key SSH with an interactive CLI or FRR ``vtysh``;
* ``netconf`` — Cisco IOS XE NETCONF/YANG with the CLI block and
  ``oper-data-format-text-block`` read-back;
* ``rest`` — Cisco NX-OS NX-API REST (``/ins``) command execution.

Credentials never live in the command payload; ``management.credential_ref``
points at an environment variable or a file, and SSH/NETCONF host keys must be
pinned by SHA-256 fingerprint.
"""

from __future__ import annotations

import hashlib
import hmac
import io
import json
import os
import re
import socket
import time
import xml.etree.ElementTree as ET
from collections.abc import Callable, Mapping
from typing import Any

from packages.agent_contracts.network_fabric import (
    NetworkFabricError,
    plan_network_fabric,
    render_switch_bgp_config,
)

FRR_VENDORS = ("sonic", "cumulus", "frr")
CISCO_VENDORS = ("cisco_ios", "cisco_ios_xr", "cisco_nxos")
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


def _fabric_device(plan: dict[str, Any]) -> dict[str, Any] | None:
    topology = plan.get("fabric_topology")
    switch = plan.get("switch_bgp") or {}
    device_id = switch.get("device_id")
    if not topology:
        return None
    if switch.get("device_role") == "gateway":
        return None
    if not device_id:
        raise SwitchFabricError("NETWORK_FABRIC_SWITCH_TOPOLOGY_DEVICE_REQUIRED")
    device = next((item for item in topology["devices"] if item["id"] == device_id), None)
    if device is None:
        raise SwitchFabricError("NETWORK_FABRIC_SWITCH_TOPOLOGY_DEVICE_MISSING")
    endpoints = []
    for link in topology["links"]:
        for endpoint in link["endpoints"]:
            if endpoint["device_id"] == device_id:
                endpoints.append({**endpoint, "cidr": link["cidr"]})
    if not endpoints:
        raise SwitchFabricError("NETWORK_FABRIC_SWITCH_UNDERLAY_LINK_REQUIRED")
    devices_by_id = {item["id"]: item for item in topology["devices"]}
    peers_by_id: dict[str, dict[str, Any]] = {}
    for link in topology["links"]:
        local_endpoint = next(
            (item for item in link["endpoints"] if item["device_id"] == device_id), None
        )
        if local_endpoint is None:
            continue
        remote_endpoint = next(
            (item for item in link["endpoints"] if item["device_id"] != device_id), None
        )
        if remote_endpoint is None:
            continue
        peer = devices_by_id[remote_endpoint["device_id"]]
        if (
            (device["role"] == "spine" and peer["role"] in ("leaf", "border_leaf"))
            or (device["role"] in ("leaf", "border_leaf") and peer["role"] == "spine")
        ):
            entry = peers_by_id.setdefault(peer["id"], {**peer, "next_hops": []})
            if remote_endpoint["ip"] not in entry["next_hops"]:
                entry["next_hops"].append(remote_endpoint["ip"])
    peers = list(peers_by_id.values())
    if not peers:
        raise SwitchFabricError("NETWORK_FABRIC_SWITCH_IBGP_UNDERLAY_PEER_REQUIRED")
    return {"device": device, "endpoints": endpoints, "peers": peers}


def _fabric_cisco_interface_commands(
    plan: dict[str, Any], vendor: str
) -> list[str]:
    selected = _fabric_device(plan)
    if selected is None:
        return []
    address_command = "ipv4 address" if vendor == "cisco_ios_xr" else "ip address"
    commands = []
    for endpoint in selected["endpoints"]:
        commands.extend([
            f"interface {endpoint['interface']}",
            f" {address_command} {endpoint['ip']} 255.255.255.254",
            " no shutdown",
            " exit",
        ])
    commands.extend([
        "interface Loopback0",
        f" {address_command} {selected['device']['loopback']} 255.255.255.255",
        " exit",
    ])
    return commands


def _fabric_cisco_static_routes(plan: dict[str, Any], vendor: str) -> list[str]:
    selected = _fabric_device(plan)
    if selected is None:
        return []
    routes = [
        (peer["loopback"].split("/")[0], next_hop)
        for peer in selected["peers"]
        for next_hop in peer["next_hops"]
    ]
    if vendor != "cisco_ios_xr":
        return [
            f"ip route {destination} 255.255.255.255 {next_hop}"
            for destination, next_hop in routes
        ]
    commands = ["router static", " address-family ipv4 unicast"]
    commands.extend(f"  {destination}/32 {next_hop}" for destination, next_hop in routes)
    commands.extend([" exit-address-family", "exit"])
    return commands


def _fabric_frr_config(plan: dict[str, Any]) -> str:
    selected = _fabric_device(plan)
    if selected is None:
        return ""
    lines = []
    for endpoint in selected["endpoints"]:
        lines.extend([
            f"interface {endpoint['interface']}",
            f" ip address {endpoint['ip']}/31",
            "!",
        ])
    for peer in selected["peers"]:
        for next_hop in peer["next_hops"]:
            lines.append(f"ip route {peer['loopback'].split('/')[0]}/32 {next_hop}")
    lines.extend([
        "interface lo",
        f" ip address {selected['device']['loopback']}/32",
        "!",
        f"router bgp {plan['switch_bgp']['local_asn']}",
        f" bgp router-id {selected['device']['loopback']}",
    ])
    for peer in selected["peers"]:
        lines.extend([
            f" neighbor {peer['loopback']} remote-as {plan['switch_bgp']['local_asn']}",
            f" neighbor {peer['loopback']} update-source lo",
        ])
    lines.extend([" address-family ipv4 unicast"])
    for peer in selected["peers"]:
        lines.append(f"  neighbor {peer['loopback']} activate")
        if selected["device"]["role"] == "spine":
            lines.append(f"  neighbor {peer['loopback']} route-reflector-client")
    lines.extend([" exit-address-family", "!"])
    return "\n".join(lines) + "\n"


def switch_config_commands(plan: dict[str, Any]) -> list[str]:
    """Render an ordered, reviewable command list for interactive Cisco CLI."""

    switch = plan["switch_bgp"]
    if switch["vendor"] in ("cisco_ios", "cisco_nxos"):
        commands = ["configure terminal"]
        commands.extend(_fabric_cisco_interface_commands(plan, switch["vendor"]))
        commands.extend(_fabric_cisco_static_routes(plan, switch["vendor"]))
        commands.append(f"router bgp {switch['local_asn']}")
        selected_fabric = _fabric_device(plan)
        local_router_id = (
            selected_fabric["device"]["loopback"]
            if selected_fabric else switch["router_id"]
        )
        commands.append(f" bgp router-id {local_router_id}")
        if selected_fabric:
            for peer in selected_fabric["peers"]:
                commands += [
                    f" neighbor {peer['loopback']} remote-as {switch['local_asn']}",
                    f" neighbor {peer['loopback']} update-source Loopback0",
                ]
        groups = switch.get("peer_groups", [])
        grouped = {
            neighbor.get("peer_group")
            for neighbor in switch["neighbors"]
            if neighbor.get("peer_group")
        }
        for group in groups:
            if group["name"] not in grouped:
                continue
            keepalive = group["keepalive_seconds"]
            hold = group["hold_seconds"]
            commands += [
                f" neighbor {group['name']} peer-group",
                f" neighbor {group['name']} remote-as {group['peer_asn']}",
                f" neighbor {group['name']} timers {keepalive} {hold}",
            ]
            if group["bfd_enabled"]:
                commands.append(f" neighbor {group['name']} fall-over bfd")
        for neighbor in switch["neighbors"]:
            if neighbor.get("peer_group"):
                commands += [
                    f" neighbor {neighbor['peer_ip']} peer-group {neighbor['peer_group']}",
                    f" neighbor {neighbor['peer_ip']} description {neighbor['name']}",
                    f" neighbor {neighbor['peer_ip']} update-source {neighbor['local_ip']}",
                ]
            else:
                commands += [
                    f" neighbor {neighbor['peer_ip']} remote-as {neighbor['peer_asn']}",
                    f" neighbor {neighbor['peer_ip']} description {neighbor['name']}",
                    f" neighbor {neighbor['peer_ip']} update-source {neighbor['local_ip']}",
                ]
        commands += [" address-family ipv4 unicast"]
        for neighbor in switch["neighbors"]:
            commands.append(f"  neighbor {neighbor['peer_ip']} activate")
        if selected_fabric:
            for peer in selected_fabric["peers"]:
                commands.append(f"  neighbor {peer['loopback']} activate")
                if selected_fabric["device"]["role"] == "spine":
                    commands.append(f"  neighbor {peer['loopback']} route-reflector-client")
        commands += [" exit-address-family", "end", "write memory"]
        return commands
    if switch["vendor"] == "cisco_ios_xr":
        commands = ["configure terminal"]
        commands.extend(_fabric_cisco_interface_commands(plan, switch["vendor"]))
        commands.extend(_fabric_cisco_static_routes(plan, switch["vendor"]))
        commands.append(f"router bgp {switch['local_asn']}")
        selected_fabric = _fabric_device(plan)
        local_router_id = (
            selected_fabric["device"]["loopback"]
            if selected_fabric else switch["router_id"]
        )
        commands.append(f" bgp router-id {local_router_id}")
        if selected_fabric:
            for peer in selected_fabric["peers"]:
                commands += [
                    f" neighbor {peer['loopback']}",
                    f"  remote-as {switch['local_asn']}",
                    "  update-source Loopback0",
                    "  address-family ipv4 unicast",
                ]
                if selected_fabric["device"]["role"] == "spine":
                    commands.append("   route-reflector-client")
                commands += ["  exit", " exit"]
        for neighbor in switch["neighbors"]:
            commands += [
                f" neighbor {neighbor['peer_ip']}",
                f"  remote-as {neighbor['peer_asn']}",
                f"  description {neighbor['name']}",
                f"  update-source {neighbor['local_ip']}",
                "  address-family ipv4 unicast",
                "  exit",
                " exit",
            ]
        commands += ["commit", "end"]
        return commands
    raise SwitchFabricError("NETWORK_FABRIC_SWITCH_ADAPTER_UNSUPPORTED")


def switch_config_block(plan: dict[str, Any]) -> str:
    """Return the configuration body used by NETCONF ``cli-config-data-block``."""

    commands = switch_config_commands(plan)
    if not commands:
        raise SwitchFabricError("NETWORK_FABRIC_SWITCH_CONFIG_EMPTY")
    if commands[0] == "configure terminal":
        commands = commands[1:]
    for trailer in ("write memory", "commit", "end"):
        if commands and commands[-1] == trailer:
            commands = commands[:-1]
    return "\n".join(commands)


def _resolve_ca_path(reference: str, environ: Mapping[str, str] | None) -> str:
    source = os.environ if environ is None else environ
    if reference.startswith("env:"):
        path = source.get(reference[4:], "")
    else:
        path = reference[5:]
    if not path or not os.path.isfile(path):
        raise SwitchFabricError("NETWORK_FABRIC_SWITCH_CA_UNAVAILABLE")
    return path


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
    """Parse IOS/NX-OS/FRR ``show bgp summary`` text.

    In a summary table an established session shows a numeric
    ``State/PfxRcd`` value; an active/failed session shows a word such as
    ``Active``, ``Idle`` or ``Connect``. Older FRR output may also print
    ``Established`` explicitly, so both forms are accepted.
    """

    sessions: list[dict[str, Any]] = []
    seen: set[str] = set()
    for line in output.splitlines():
        stripped = line.strip()
        if not stripped or stripped.lower().startswith("neighbor"):
            continue
        match = re.match(r"(\d{1,3}(?:\.\d{1,3}){3})\s+(.*)$", stripped)
        if not match:
            continue
        peer, remainder = match.group(1), match.group(2)
        if peer in seen:
            continue
        lowered = remainder.lower()
        state = "unknown"
        if "established" in lowered or "estab" in lowered:
            state = "established"
        else:
            tokens = remainder.split()
            if tokens:
                last = tokens[-1].strip("()").lower()
                if last.isdigit() or last == "policy":
                    state = "established"
                elif last in {
                    "active",
                    "idle",
                    "connect",
                    "opensent",
                    "openconfirm",
                    "closing",
                    "nosuchneighbor",
                }:
                    state = last
                elif len(tokens) >= 2 and tokens[-2].strip("()").lower() in {
                    "active",
                    "idle",
                    "connect",
                    "opensent",
                    "openconfirm",
                    "closing",
                }:
                    state = tokens[-2].strip("()").lower()
        seen.add(peer)
        sessions.append({"peer": peer, "state": state})
    if not sessions:
        return [], "NETWORK_FABRIC_SWITCH_BGP_SUMMARY_UNPARSED"
    return sessions, ""


def _apply_frr(client: Any, plan: dict[str, Any], management: Mapping[str, Any]) -> None:
    timeout = float(management["command_timeout"])
    config = render_switch_bgp_config(plan)
    config += _fabric_frr_config(plan)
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


class _NetconfSession:
    """A minimal NETCONF 1.0 client with an explicitly pinned SSH host key."""

    _DELIMITER = b"]]>]]>"

    def __init__(
        self,
        management: Mapping[str, Any],
        password: str,
        private_key_path: str | None,
    ) -> None:
        import paramiko

        self._management = management
        self._message_id = 0
        host = str(management["host"])
        port = int(management["port"])
        timeout = float(management["connect_timeout"])
        expected = str(management["host_key_sha256"])
        try:
            self._transport = paramiko.Transport(
                socket.create_connection((host, port), timeout=timeout)
            )
            self._transport.start_client(timeout=timeout)
            remote_key = self._transport.get_remote_server_key()
            digest = hashlib.sha256(remote_key.asbytes()).hexdigest()
            if not hmac.compare_digest(digest, expected):
                raise SwitchFabricError("NETWORK_FABRIC_SWITCH_HOST_KEY_MISMATCH")
            if private_key_path:
                key = _load_private_key(paramiko, private_key_path, password)
                self._transport.auth_publickey(str(management["username"]), key)
            else:
                self._transport.auth_password(str(management["username"]), password)
            if not self._transport.is_active():
                raise SwitchFabricError("NETWORK_FABRIC_SWITCH_NETCONF_AUTH_FAILED")
            self._channel = self._transport.open_session(timeout=timeout)
            self._channel.settimeout(float(management["command_timeout"]))
            self._channel.invoke_subsystem("netconf")
            self._channel.send(
                b'<?xml version="1.0" encoding="UTF-8"?>'
                b'<hello xmlns="urn:ietf:params:xml:ns:netconf:base:1.0">'
                b"<capabilities><capability>urn:ietf:params:netconf:base:1.0"
                b"</capability></capabilities></hello>" + self._DELIMITER
            )
            hello = self._read_reply()
            if b"<hello" not in hello:
                raise SwitchFabricError("NETWORK_FABRIC_SWITCH_NETCONF_HELLO_FAILED")
        except SwitchFabricError:
            self.close()
            raise
        except Exception as exc:
            self.close()
            raise SwitchFabricError("NETWORK_FABRIC_SWITCH_NETCONF_CONNECT_FAILED") from exc

    def _read_reply(self) -> bytes:
        buffer = b""
        deadline = time.monotonic() + float(self._management["command_timeout"])
        while time.monotonic() < deadline:
            try:
                chunk = self._channel.recv(65535)
            except Exception as exc:
                raise SwitchFabricError("NETWORK_FABRIC_SWITCH_NETCONF_TIMEOUT") from exc
            if not chunk:
                raise SwitchFabricError("NETWORK_FABRIC_SWITCH_NETCONF_CLOSED")
            buffer += chunk
            if self._DELIMITER in buffer:
                return buffer.split(self._DELIMITER, 1)[0]
        raise SwitchFabricError("NETWORK_FABRIC_SWITCH_NETCONF_TIMEOUT")

    def rpc(self, body: str) -> str:
        self._message_id += 1
        envelope = (
            f'<rpc message-id="{self._message_id}" '
            'xmlns="urn:ietf:params:xml:ns:netconf:base:1.0">'
            f"{body}</rpc>"
        )
        self._channel.send(envelope.encode("utf-8") + self._DELIMITER)
        reply = self._read_reply().decode("utf-8", "replace")
        try:
            root = ET.fromstring(reply)
        except ET.ParseError as exc:
            raise SwitchFabricError("NETWORK_FABRIC_SWITCH_NETCONF_REPLY_INVALID") from exc
        errors = [node for node in root.iter() if node.tag.rsplit("}", 1)[-1] == "error"]
        if errors:
            messages = [
                (node.text or "").strip()
                for node in root.iter()
                if node.tag.rsplit("}", 1)[-1] == "error-message"
            ]
            detail = messages[0] if messages else "NETCONF rpc error"
            raise SwitchFabricError(
                f"NETWORK_FABRIC_SWITCH_NETCONF_RPC_FAILED: {detail[:300]}"
            )
        return reply

    def edit_config(self, config_block: str) -> str:
        escaped = (
            config_block.replace("&", "&amp;")
            .replace("<", "&lt;")
            .replace(">", "&gt;")
        )
        return self.rpc(
            "<edit-config><target><running/></target><config>"
            f"<cli-config-data-block>{escaped}</cli-config-data-block>"
            "</config></edit-config>"
        )

    def save_config(self) -> str:
        return self.rpc(
            '<cisco-ia:save-config xmlns:cisco-ia="http://cisco.com/yang/cisco-ia"/>'
        )

    def exec_text(self, command: str) -> str:
        escaped = (
            command.replace("&", "&amp;").replace("<", "&lt;").replace(">", "&gt;")
        )
        reply = self.rpc(
            "<get><filter><oper-data-format-text-block>"
            f"<exec>{escaped}</exec>"
            "</oper-data-format-text-block></filter></get>"
        )
        try:
            root = ET.fromstring(reply)
        except ET.ParseError as exc:
            raise SwitchFabricError("NETWORK_FABRIC_SWITCH_NETCONF_REPLY_INVALID") from exc
        chunks = [
            (node.text or "")
            for node in root.iter()
            if node.tag.rsplit("}", 1)[-1] == "response"
        ]
        if not chunks:
            raise SwitchFabricError("NETWORK_FABRIC_SWITCH_NETCONF_OPER_DATA_UNAVAILABLE")
        return "\n".join(chunks)

    def close(self) -> None:
        for resource in ("_channel", "_transport"):
            try:
                item = getattr(self, resource, None)
                if item is not None:
                    item.close()
            except Exception:
                pass


def _load_private_key(paramiko: Any, path: str, password: str) -> Any:
    errors: list[Exception] = []
    for key_class in (
        paramiko.RSAKey,
        paramiko.ECDSAKey,
        getattr(paramiko, "Ed25519Key", None),
    ):
        if key_class is None:
            continue
        try:
            return key_class.from_private_key_file(path, password=password)
        except Exception as exc:  # try the next key type
            errors.append(exc)
    raise SwitchFabricError("NETWORK_FABRIC_SWITCH_KEY_UNREADABLE") from (
        errors[-1] if errors else None
    )


class _NxapiClient:
    """Cisco NX-API REST (``/ins``) command client."""

    def __init__(
        self,
        management: Mapping[str, Any],
        password: str,
        ca_path: str | None,
    ) -> None:
        import httpx

        self._management = management
        verify: bool | str = bool(management["verify_tls"])
        if ca_path:
            verify = ca_path
        self._client = httpx.Client(
            base_url=f"https://{management['host']}:{management['port']}",
            auth=(str(management["username"]), password),
            verify=verify,
            timeout=float(management["command_timeout"]),
        )

    def _post(self, command: str, output_format: str = "text") -> str:
        payload = {
            "ins_api": {
                "version": "1.0",
                "type": "cli",
                "chunk": "0",
                "sid": "1",
                "input": command,
                "output_format": output_format,
            }
        }
        try:
            response = self._client.post(str(self._management["rest_path"]), json=payload)
            response.raise_for_status()
            document = response.json()
        except Exception as exc:
            raise SwitchFabricError("NETWORK_FABRIC_SWITCH_REST_REQUEST_FAILED") from exc
        try:
            output = document["ins_api"]["outputs"][0]
        except (KeyError, IndexError, TypeError) as exc:
            raise SwitchFabricError("NETWORK_FABRIC_SWITCH_REST_REPLY_INVALID") from exc
        code = str(output.get("code", "200"))
        if code not in ("200", "0"):
            detail = str(output.get("msg") or output.get("body") or "NX-API error")
            raise SwitchFabricError(
                f"NETWORK_FABRIC_SWITCH_REST_COMMAND_FAILED: {detail[:300]}"
            )
        body = output.get("body")
        if isinstance(body, str):
            return body
        if isinstance(body, dict):
            return json.dumps(body, ensure_ascii=False)
        return ""

    def apply(self, commands: list[str]) -> None:
        self._post(" ; ".join(commands))

    def summary(self) -> str:
        return self._post("show bgp ipv4 unicast summary")

    def close(self) -> None:
        try:
            self._client.close()
        except Exception:
            pass


def _default_netconf_factory(
    management: Mapping[str, Any], password: str, private_key_path: str | None
) -> _NetconfSession:
    return _NetconfSession(management, password, private_key_path)


def _default_rest_factory(
    management: Mapping[str, Any], password: str, ca_path: str | None
) -> _NxapiClient:
    return _NxapiClient(management, password, ca_path)


def _apply_netconf(client: Any, plan: dict[str, Any], management: Mapping[str, Any]) -> None:
    client.edit_config(switch_config_block(plan))
    client.save_config()


def _verify_netconf(client: Any) -> tuple[list[dict[str, Any]], str]:
    return _parse_text_summary(client.exec_text("show bgp ipv4 unicast summary"))


def _apply_rest(client: Any, plan: dict[str, Any], management: Mapping[str, Any]) -> None:
    client.apply(switch_config_commands(plan))


def _verify_rest(client: Any) -> tuple[list[dict[str, Any]], str]:
    return _parse_text_summary(client.summary())


def apply_switch_bgp(
    value: Any,
    *,
    mode: str = "apply",
    deployment_id: str,
    change_approval_id: str | None = None,
    environ: Mapping[str, str] | None = None,
    client_factory: Callable[[Mapping[str, Any], str, str | None], Any] | None = None,
    netconf_factory: Callable[[Mapping[str, Any], str, str | None], Any] | None = None,
    rest_factory: Callable[[Mapping[str, Any], str, str | None], Any] | None = None,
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

    password = str(management.get("password") or "")
    if not password:
        password = _resolve_ref(str(management["credential_ref"]), environ)
    private_key_path = None
    if management.get("private_key_ref"):
        private_key_path = _resolve_key_path(str(management["private_key_ref"]), environ)
    transport = str(management["transport"])
    ca_path = None
    if transport == "rest" and management.get("ca_ref"):
        ca_path = _resolve_ca_path(str(management["ca_ref"]), environ)
    if transport == "netconf":
        if switch["vendor"] != "cisco_ios":
            raise SwitchFabricError("NETWORK_FABRIC_SWITCH_NETCONF_VENDOR_UNSUPPORTED")
        factory = netconf_factory or _default_netconf_factory
        client = factory(management, password, private_key_path)
    elif transport == "rest":
        if switch["vendor"] != "cisco_nxos":
            raise SwitchFabricError("NETWORK_FABRIC_SWITCH_REST_VENDOR_UNSUPPORTED")
        factory = rest_factory or _default_rest_factory
        client = factory(management, password, ca_path)
    else:
        factory = client_factory or _default_client_factory
        client = factory(management, password, private_key_path)

    side_effects = False
    try:
        if transport == "netconf":
            if mode == "apply":
                _apply_netconf(client, plan, management)
                side_effects = True
            sessions, observation_error = _verify_netconf(client)
        elif transport == "rest":
            if mode == "apply":
                _apply_rest(client, plan, management)
                side_effects = True
            sessions, observation_error = _verify_rest(client)
        elif switch["vendor"] in FRR_VENDORS:
            if mode == "apply":
                _apply_frr(client, plan, management)
                side_effects = True
            sessions, observation_error = _verify_frr(client, management)
        else:
            if mode == "apply":
                _apply_interactive(client, plan, management)
                side_effects = True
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
    selected_fabric = _fabric_device(plan)
    if selected_fabric:
        expected.extend(peer["loopback"].split("/")[0] for peer in selected_fabric["peers"])
    expected = list(dict.fromkeys(expected))
    missing = [address for address in expected if address not in established]
    verified = bool(expected) and not missing and not observation_error
    if transport == "netconf":
        config_text = switch_config_block(plan) + "\n"
    elif switch["vendor"] in FRR_VENDORS:
        config_text = render_switch_bgp_config(plan) + _fabric_frr_config(plan)
    else:
        config_text = "\n".join(switch_config_commands(plan)) + "\n"
    return {
        "switch_bgp_mode": mode,
        "switch_bgp_deployment_id": deployment_id,
        "switch_bgp_change_approval_id": (change_approval_id or "").strip() or None,
        "switch_bgp_vendor": switch["vendor"],
        "switch_bgp_transport": transport,
        "switch_bgp_management": {
            "host": management["host"],
            "port": management["port"],
            "username": management["username"],
            "transport": transport,
        },
        "switch_bgp_config_sha256": hashlib.sha256(config_text.encode("utf-8")).hexdigest(),
        "switch_bgp_sessions": sessions,
        "switch_bgp_missing_peers": missing,
        "switch_bgp_observation_error": observation_error,
        "switch_bgp_verified": verified,
        "switch_bgp_gate_ready": verified,
        "side_effects": side_effects,
    }


class SwitchFabricFleetError(SwitchFabricError):
    def __init__(self, code: str, evidence: dict[str, Any], side_effects: bool) -> None:
        super().__init__(code, side_effects=side_effects)
        self.evidence = evidence


def apply_switch_bgp_fleet(
    value: Any,
    *,
    mode: str = "apply",
    deployment_id: str,
    change_approval_id: str | None = None,
    environ: Mapping[str, str] | None = None,
    client_factory: Callable[[Mapping[str, Any], str, str | None], Any] | None = None,
    netconf_factory: Callable[[Mapping[str, Any], str, str | None], Any] | None = None,
    rest_factory: Callable[[Mapping[str, Any], str, str | None], Any] | None = None,
) -> dict[str, Any]:
    """Apply or observe a bounded, ordered multi-switch BGP deployment.

    Devices are applied in dependency order first. Only after every device has
    accepted its configuration does the executor perform a second read-back
    pass, so RR sessions are not incorrectly gated before clients are configured.
    """
    if mode not in ("apply", "status"):
        raise SwitchFabricFleetError("NETWORK_FABRIC_SWITCH_FLEET_MODE_INVALID", {}, False)
    if not isinstance(value, dict) or not isinstance(value.get("spec"), dict):
        raise SwitchFabricFleetError("NETWORK_FABRIC_SWITCH_FLEET_SPEC_INVALID", {}, False)
    spec = value["spec"]
    shared = spec.get("switch_bgp")
    devices = shared.get("devices") if isinstance(shared, dict) else None
    if not isinstance(devices, list) or not devices:
        raise SwitchFabricFleetError("NETWORK_FABRIC_SWITCH_FLEET_DEVICES_REQUIRED", {}, False)
    if len(devices) > 128:
        raise SwitchFabricFleetError("NETWORK_FABRIC_SWITCH_FLEET_DEVICE_LIMIT_EXCEEDED", {}, False)

    for item in devices:
        if not isinstance(item, dict):
            raise SwitchFabricFleetError("NETWORK_FABRIC_SWITCH_FLEET_DEVICE_INVALID", {}, False)

    topology = spec.get("fabric_topology") or {}
    topology_devices = topology.get("devices", []) if topology.get("enabled") else []
    topology_by_id = {
        item.get("id"): item for item in topology_devices if isinstance(item, dict)
    }
    if topology.get("enabled"):
        fleet_ids = {
            item.get("id")
            for item in devices
            if isinstance(item, dict) and item.get("role") != "gateway"
        }
        if fleet_ids != set(topology_by_id):
            raise SwitchFabricFleetError(
                "NETWORK_FABRIC_SWITCH_FLEET_TOPOLOGY_COVERAGE_MISMATCH", {}, False
            )
        for item in devices:
            if item.get("role") == "gateway":
                continue
            topology_device = topology_by_id.get(item.get("id"))
            if not topology_device or topology_device.get("role") != item.get("role"):
                raise SwitchFabricFleetError(
                    "NETWORK_FABRIC_SWITCH_FLEET_TOPOLOGY_ROLE_MISMATCH", {}, False
                )

    role_order = {"spine": 10, "border_leaf": 20, "leaf": 30, "gateway": 40}
    routing = spec.get("routing")
    bgp_routing = routing.get("bgp") if isinstance(routing, dict) else None
    routing_peers = bgp_routing.get("peers") if isinstance(bgp_routing, dict) else None
    topology_enabled = bool(topology.get("enabled"))
    if not isinstance(routing_peers, list) or (not routing_peers and not topology_enabled):
        raise SwitchFabricFleetError(
            "NETWORK_FABRIC_SWITCH_FLEET_ROUTING_PEERS_REQUIRED", {}, False
        )
    routing_by_name = {
        str(peer.get("name")): peer
        for peer in routing_peers
        if isinstance(peer, dict) and isinstance(peer.get("name"), str)
    }
    if len(routing_by_name) != len(routing_peers):
        raise SwitchFabricFleetError("NETWORK_FABRIC_SWITCH_FLEET_ROUTING_PEERS_INVALID", {}, False)
    seen: set[str] = set()
    covered_peers: set[str] = set()
    ordered: list[tuple[int, dict[str, Any]]] = []
    for device in devices:
        if not isinstance(device, dict):
            raise SwitchFabricFleetError("NETWORK_FABRIC_SWITCH_FLEET_DEVICE_INVALID", {}, False)
        device_id = str(device.get("id") or "")
        role = str(device.get("role") or "")
        if not re.fullmatch(r"[a-zA-Z0-9][a-zA-Z0-9_.-]{0,62}", device_id) or device_id in seen:
            raise SwitchFabricFleetError(
                "NETWORK_FABRIC_SWITCH_FLEET_DEVICE_ID_INVALID", {}, False
            )
        if role not in role_order:
            raise SwitchFabricFleetError(
                "NETWORK_FABRIC_SWITCH_FLEET_DEVICE_ROLE_INVALID", {}, False
            )
        if not isinstance(device.get("neighbors"), list) or (
            not device["neighbors"] and not topology_enabled
        ):
            raise SwitchFabricFleetError(
                "NETWORK_FABRIC_SWITCH_FLEET_NEIGHBORS_REQUIRED", {}, False
            )
        if topology_enabled and device.get("role") != "gateway":
            expected_asn = shared.get("local_asn")
            if device.get("local_asn", expected_asn) != expected_asn:
                raise SwitchFabricFleetError(
                    "NETWORK_FABRIC_SWITCH_FLEET_FABRIC_ASN_MISMATCH", {}, False
                )
        neighbor_names = {
            str(neighbor.get("name"))
            for neighbor in device["neighbors"]
            if isinstance(neighbor, dict) and isinstance(neighbor.get("name"), str)
        }
        if (
            len(neighbor_names) != len(device["neighbors"])
            or not neighbor_names.issubset(routing_by_name)
        ):
            raise SwitchFabricFleetError(
                "NETWORK_FABRIC_SWITCH_FLEET_NEIGHBOR_REFERENCE_INVALID", {}, False
            )
        management = device.get("management")
        if not isinstance(management, dict):
            raise SwitchFabricFleetError("NETWORK_FABRIC_SWITCH_MANAGEMENT_REQUIRED", {}, False)
        credential_ref = str(management.get("credential_ref") or "")
        if not (
            credential_ref.startswith("env:")
            or credential_ref.startswith("file:")
            or (credential_ref.startswith("plugin://") and management.get("password"))
        ):
            raise SwitchFabricFleetError(
                "NETWORK_FABRIC_SWITCH_FLEET_CREDENTIAL_REFERENCE_UNSUPPORTED", {}, False
            )
        covered_peers.update(neighbor_names)
        seen.add(device_id)
        order = device.get("deployment_order", role_order[role])
        if (
            isinstance(order, bool)
            or not isinstance(order, int)
            or order < 0
            or order > 65535
        ):
            raise SwitchFabricFleetError(
                "NETWORK_FABRIC_SWITCH_FLEET_DEPLOYMENT_ORDER_INVALID", {}, False
            )
        ordered.append((order, device))

    if covered_peers != set(routing_by_name):
        raise SwitchFabricFleetError(
            "NETWORK_FABRIC_SWITCH_FLEET_PEER_COVERAGE_INCOMPLETE", {}, False
        )
    ordered.sort(key=lambda item: (item[0], str(item[1]["id"])))
    evidence: dict[str, Any] = {
        "switch_fabric_mode": mode,
        "switch_fabric_deployment_id": deployment_id,
        "switch_fabric_device_count": len(ordered),
        "switch_fabric_devices": [],
        "switch_fabric_verified": False,
        "switch_fabric_failed_device": None,
    }
    side_effects = False

    def device_value(device: dict[str, Any]) -> dict[str, Any]:
        switch = {
            "enabled": True,
            "vendor": device.get("vendor", shared.get("vendor")),
            "local_asn": device.get("local_asn", shared.get("local_asn")),
            "router_id": (
                topology_by_id[device["id"]]["loopback"].split("/")[0]
                if device.get("id") in topology_by_id else device.get("router_id")
            ),
            "device_id": device.get("id") if device.get("id") in topology_by_id else None,
            "device_role": device.get("role"),
            "peer_groups": device.get("peer_groups", shared.get("peer_groups", [])),
            "neighbors": device["neighbors"],
            "management": device.get("management"),
        }
        device_spec = dict(spec)
        device_spec["switch_bgp"] = switch
        device_routing = dict(routing)
        device_bgp_routing = dict(bgp_routing)
        selected_names = {str(neighbor["name"]) for neighbor in device["neighbors"]}
        device_bgp_routing["peers"] = [
            peer for peer in routing_peers if str(peer.get("name")) in selected_names
        ]
        device_routing["bgp"] = device_bgp_routing
        device_spec["routing"] = device_routing
        device_payload = dict(value)
        device_payload["spec"] = device_spec
        return device_payload

    def run_device(device: dict[str, Any], requested_mode: str) -> dict[str, Any]:
        result = apply_switch_bgp(
            device_value(device),
            mode=requested_mode,
            deployment_id=deployment_id,
            change_approval_id=change_approval_id,
            environ=environ,
            client_factory=client_factory,
            netconf_factory=netconf_factory,
            rest_factory=rest_factory,
        )
        result["switch_device_id"] = device["id"]
        result["switch_device_role"] = device["role"]
        return result

    for _, device in ordered:
        try:
            result = run_device(device, mode)
            evidence["switch_fabric_devices"].append(result)
            side_effects = side_effects or bool(result.get("side_effects"))
            if mode == "status" and not result.get("switch_bgp_verified"):
                evidence["switch_fabric_failed_device"] = device["id"]
                evidence["switch_fabric_failure_code"] = "NETWORK_FABRIC_SWITCH_DEVICE_NOT_VERIFIED"
                evidence["side_effects"] = side_effects
                raise SwitchFabricFleetError(
                    "NETWORK_FABRIC_SWITCH_FLEET_DEVICE_NOT_VERIFIED", evidence, side_effects
                )
        except SwitchFabricFleetError:
            raise
        except SwitchFabricError as exc:
            side_effects = side_effects or exc.side_effects
            evidence["switch_fabric_failed_device"] = device["id"]
            evidence["switch_fabric_failure_code"] = exc.code
            evidence["side_effects"] = side_effects
            raise SwitchFabricFleetError(
                "NETWORK_FABRIC_SWITCH_FLEET_DEVICE_FAILED", evidence, side_effects
            ) from exc

    if mode == "apply":
        for index, (_, device) in enumerate(ordered):
            try:
                status_result = run_device(device, "status")
                applied_result = evidence["switch_fabric_devices"][index]
                merged_result = {
                    **applied_result,
                    **status_result,
                    "side_effects": bool(applied_result.get("side_effects")),
                }
                evidence["switch_fabric_devices"][index] = merged_result
                if not status_result.get("switch_bgp_verified"):
                    evidence["switch_fabric_failed_device"] = device["id"]
                    evidence["switch_fabric_failure_code"] = (
                        "NETWORK_FABRIC_SWITCH_DEVICE_NOT_VERIFIED"
                    )
                    evidence["side_effects"] = side_effects
                    raise SwitchFabricFleetError(
                        "NETWORK_FABRIC_SWITCH_FLEET_DEVICE_NOT_VERIFIED", evidence, side_effects
                    )
            except SwitchFabricFleetError:
                raise
            except SwitchFabricError as exc:
                evidence["switch_fabric_failed_device"] = device["id"]
                evidence["switch_fabric_failure_code"] = exc.code
                evidence["side_effects"] = side_effects
                raise SwitchFabricFleetError(
                    "NETWORK_FABRIC_SWITCH_FLEET_DEVICE_FAILED", evidence, side_effects
                ) from exc

    evidence["switch_fabric_verified"] = bool(evidence["switch_fabric_devices"]) and all(
        item.get("switch_bgp_verified") for item in evidence["switch_fabric_devices"]
    )
    evidence["switch_fabric_gate_ready"] = bool(evidence["switch_fabric_devices"]) and all(
        item.get("switch_bgp_gate_ready", item.get("switch_bgp_verified"))
        for item in evidence["switch_fabric_devices"]
    )
    evidence["side_effects"] = side_effects
    return evidence
