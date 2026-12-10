# Target node user-data

`target-node-user-data.yaml` is a complete, reviewable example of the one
cloud-init document a Target node boots with. It is generated from
`packages/agent_contracts/os_user_data.py`; the example key and values are
placeholders and must be replaced.

The production document is rendered per node by the Target Agent:

```json
{
  "action": "target.os.user_data.render",
  "payload": {
    "hostname": "target-01",
    "host_role": "worker",
    "admin_user": "aiagent",
    "ip_family": "dualstack",
    "ssh_authorized_keys": ["ssh-ed25519 AAAA..."],
    "ntp_sources": ["10.0.0.1"],
    "expected_links": ["bond_control", "bond_data"]
  }
}
```

The command returns `content`, its `sha256` and the facts it used. It has no
side effects, never accepts a plaintext password, and refuses a document whose
account is `root`. The rendered file is attached as the Ironic/BMC `user_data`
for that host; `networkData` remains the single owner of addresses, bonds and
VLANs.

The first-boot script asserts the declared links exist, applies the sysctl
baseline and GRO preferences, writes `/var/lib/ai-agent-studio/first-boot.json`
and fails the boot when an expected link is missing. This is the project-owned
replacement for vendor appliance bootstrap scripts: no vendor names, no vendor
account and no vendor network profile are embedded.
