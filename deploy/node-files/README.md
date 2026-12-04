# Target node files

This directory holds the reviewed node bootstrap manifest. The scripts live in
the target OS image under `/node_files`; they are not duplicated here.

Both Agents execute the same shared runner. EPH uses
`eph.node_files.execute` for the live-OS bundle; Target uses
`target.node_files.execute` for the installed node bundle. Payload:

~~~json
{
  "bundle_dir": "/node_files",
  "manifest": "manifest.yaml",
  "resume": true,
  "dry_run": false,
  "env": {"NODE_NAME": "cp-01"},
  "stages": [
    {"phase": "preinit", "script": "preinit.sh", "args": [], "timeout_seconds": 900},
    {"phase": "prekubeadm", "script": "prepare_cloud_init.sh", "timeout_seconds": 600}
  ]
}
~~~

Before running anything, inspect the real bundle from a host that has it:

```bash
python3 tools/node_files.py inspect --bundle /node_files
python3 tools/node_files.py dry-run --bundle /node_files --manifest manifest.yaml
```

`inspect` performs no writes and no execution. It lists every `.sh` file with
its SHA-256, size, executable bit, a filename-based phase hint and a
`sensitive_name` flag (keys, `id_rsa*`, `authorized_keys`, KMS material). The
Agent exposes the same evidence as read-only `eph.node_files.inspect` and
`target.node_files.inspect`.

Rules enforced by `packages/node_files_runner.py` (both Agents share it):

- the bundle must resolve inside `/node_files` or
  `/opt/ai-agent-stack/node-files` (override with `NODE_FILES_ALLOWED_ROOTS`);
- each script is relative to the bundle, ends in `.sh`, cannot contain `..`,
  and its resolved path must stay inside the bundle;
- payload `stages` wins; otherwise `manifest.yaml` or the requested `manifest`;
- phases are `preinit`, `prekubeadm`, `postkubeadm`, `finalize`, in payload order
  and a later phase cannot move back to an earlier one;
- `dry_run: true` validates and hashes every stage without running anything;
- each script runs with `/bin/bash -euo pipefail`, a minimal environment and a
  1-3600 second timeout; the whole process group is killed on timeout;
- stdout/stderr are capped at 64 KiB per stage; scripts inherit a minimal
  environment plus the explicitly supplied uppercase `env` map (max 64 keys);
- `phase:script:sha256` success markers live in
  `/var/lib/ai-agent-stack/node-files/state.json`; changed scripts run again,
  unchanged ones are skipped when `resume` is true; the manifest digest is
  re-read on every command, so an edited stage always runs again;
- the first failed stage stops the bundle and returns its exit code and logs.

The Agent does not invent missing scripts. A payload that names a script outside
the bundle or a bundle outside the allowlist is blocked before anything runs.
