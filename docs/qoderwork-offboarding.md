# Qoderwork offboarding

This is the operational half of replacing Qoderwork. It runs on the workstation,
not on the platform API, because Qoderwork is an external desktop product.

The tool is `tools/qoderwork_offboard.py`. It is idempotent: the backup is copied
first, then the active path is moved out, and a second run discovers nothing.

## Safe sequence

1. **Export and inspect**

   ```bash
   python3 tools/qoderwork_offboard.py
   ```

   This writes `offboard-report.json` and `offboard-report.md` under
   `~/.qoderwork-offboard/<timestamp>/`. It lists credential-bearing files but
   never reads or prints their values. The original installation is untouched.

2. **Move the local installation out**

   ```bash
   python3 tools/qoderwork_offboard.py --apply
   ```

   Discovered application bundles, config, caches, logs and launch agents are
   copied into `files/` and then removed from their active location. A failed
   move is reported and returns a non-zero exit code; the backup remains.

3. **Revoke remote access**

   The report includes the checklist. A local script cannot revoke a vendor
   session, a model key or a Git OAuth grant. Complete these in the vendor and
   Git provider consoles:

   - every Qoderwork session and device;
   - model-provider keys that were issued to Qoderwork;
   - GitHub/GitLab PATs, OAuth grants, deploy keys and webhooks;
   - CI variables, shell-profile exports and password-manager entries;
   - the subscription and payment method.

4. **Import, then delete the backup**

   Prompts, workflows and memory live under `files/`. Import what is still
   useful into the Personal Agent, confirm the replacement runner works, then
   delete the backup. Do not delete it before the remote revocations are done.

## What is discovered

| Platform | Locations |
|---|---|
| macOS | `/Applications`, `~/Applications`, `~/Library/Application Support`, `Preferences`, `Caches`, `Logs`, `LaunchAgents`, `Saved Application State` |
| Windows | `%LOCALAPPDATA%`, `%APPDATA%`, `%PROGRAMDATA%`, `%PROGRAMFILES%` |
| Linux | `~/.config`, `~/.local/share`, `~/.cache`, autostart, `/opt`, `/usr/local` |

Any file or directory whose name contains `qoder` is included. The backup root
itself is explicitly excluded so a later run cannot archive its own archive.

## Boundaries

- The tool does not kill a running process. Quit Qoderwork first; otherwise the
  application bundle may be in use and the move will fail closed.
- The tool does not edit the registry or run an MSI uninstaller. On Windows,
  remove the entry from Apps & features after the move if the vendor installer
  still lists it.
- The tool does not read secret values and does not upload anything.
- macOS may require the terminal to have Full Disk Access or the move of
  `/Applications/Qoderwork.app` may need an administrator.
