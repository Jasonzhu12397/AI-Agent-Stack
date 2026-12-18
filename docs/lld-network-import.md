# LLD network import

The LLD importer accepts an XLSX worksheet, YAML, JSON or CSV network section
and normalizes it into the infrastructure network profile contract. It does not invent hardware
facts: bond member names, VLAN IDs and IP ranges come from the LLD unless the
operator explicitly chooses the built-in default profile.

## Accepted YAML / JSON shape

```yaml
dns_servers:
  - 172.18.0.2
  - 172.18.0.3
networks:
  - name: control
    role: control
    vlan: 0
    mtu: 1500
    cidr: 172.18.0.0/24
    gateway: 172.18.0.1
    ip_pool_start: 172.18.0.10
    ip_pool_end: 172.18.0.250
    bond_name: bond-control
    bond_interfaces: [eno1, eno2]
    bond_mode: active-backup
    default_route: true
    host_roles: [control_plane]
  - name: provisioning
    role: provisioning
    vlan: 70
    cidr: 172.18.37.0/24
    gateway: 172.18.37.1
    ip_pool_start: 172.18.37.10
    ip_pool_end: 172.18.37.250
    host_roles: [control_plane, worker]
  - name: data
    role: data
    vlan: 3220
    cidr: 10.0.10.0/24
    bond_name: bond-data
    bond_interfaces: [ens1f0, ens1f1]
    bond_mode: 802.3ad
    host_roles: [worker]
  - name: storage-internal
    role: storage-internal
    vlan: 3200
    cidr: 10.130.60.0/24
    host_roles: [storage, worker]
```

Aliases such as `network`, `segment`, `type`, `vlan_id`, `subnet`, `nic`,
`bond_members`, `ippools`, `pool_start`, `pool_end` and `hosts` are accepted.
Roles `management`/`mgmt` map to `control`, `tenant` to `data`, `bmc`/`oob` to `bmc`, and `pxe`/
`boot` to `provisioning`. Missing host roles are inferred from the role.

If a network declares a CIDR but no pool, the importer derives a reviewable
pool from `.10` to `.250` inside that CIDR and skips the gateway. At least one
control network, one data network and one network carrying the `storage` host
role are required by the deployment contract.

## Accepted XLSX shape

Choose the `.xlsx` file directly in the Infrastructure console. Every
worksheet is inspected and the importer uses the first sheet that contains a
recognizable network header, so a cover sheet or a title row above the header
does not break the import. The same column names as CSV are accepted. Cell
values are converted to text, whole-number VLAN IDs stay integers, and empty
trailing cells are ignored. The upload is base64-encoded by the browser, limited
to a 4 MiB workbook, 128 columns and 256 data rows, and parsed on the API with
`calamine`; no Excel application is required. A header needs at least the
`role` column plus one of `network`/`name`, `cidr`/`subnet`, `vlan` or
`gateway`, which keeps unrelated sheets from being mistaken for the LLD.

The API contract is `{"mode":"lld","format":"xlsx","content_base64":"..."}` on
`POST /api/v1/tenants/{tenant}/projects/{project}/infrastructure-networks/lld/`.
The LLD route accepts an 8 MiB request body so a 4 MiB workbook fits together
with its base64 and JSON envelope.

## Accepted CSV shape

Export the network sheet from the site LLD as CSV with a header row. Supported
column names include:

```text
name,role,vlan,mtu,cidr,gateway,ip_pool_start,ip_pool_end,prefix,
interface,bond_name,bond_interfaces,bond_mode,default_route,host_roles,dns_servers
```

`bond_interfaces` and `host_roles` are comma-separated inside quoted cells. Direct
XLSX import finds the network sheet automatically, so a manual CSV export is
only needed for legacy tools that cannot read modern workbooks.

## Default VLAN profile

When no LLD is available, `mode=default` returns the built-in profile documented
in `docs/metal3-one-click-deploy.md`. It is a working starting point, not a
replacement for site wiring validation: confirm the default NIC names and
switch VLANs before the first real deployment.

## Optional storage network

A site LLD may omit `storage-internal` when the cluster does not run Ceph.
The importer now validates only networks the LLD actually declares: a
control/data-only design renders without a storage role, while a declared
storage network still requires a `storage` host binding. The built-in default
profile keeps storage because it targets a self-contained deployment.
