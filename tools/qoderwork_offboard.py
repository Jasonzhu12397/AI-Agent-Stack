#!/usr/bin/env python3
"""Decommission Qoderwork from a workstation without losing its data.

Qoderwork is an external desktop product, so this repository cannot delete its
source code. This tool performs the operational half of the replacement:

1. discover Qoderwork applications, config, caches, logs and launch agents;
2. export every discoverable directory into an offboarding backup;
3. list credential-bearing files without printing their values;
4. move the original paths out of the active location (apply mode);
5. write a JSON and Markdown report with the remaining manual revocations.

Remote credentials cannot be revoked by a local script. The report lists the
exact actions an account owner must take: sessions, model keys, Git tokens,
OAuth grants, webhooks, shared links and billing.

Examples:
    python3 tools/qoderwork_offboard.py
    python3 tools/qoderwork_offboard.py --apply
    python3 tools/qoderwork_offboard.py --apply --backup-dir ~/qoderwork-exit
"""

from __future__ import annotations

import argparse
import json
import os
import platform as platform_module
import re
import shutil
import sys
from collections.abc import Iterable
from datetime import UTC, datetime
from pathlib import Path

PRODUCT_NAMES = ("qoderwork", "qoder")
SECRET_NAME = re.compile(r"(token|secret|credential|auth|session|cookie|key)", re.I)
MANUAL_STEPS = [
    "Sign in to the Qoderwork account and revoke every active session and device.",
    (
        "Revoke the model-provider API keys issued to Qoderwork, then issue new "
        "keys only to the replacement runner."
    ),
    (
        "Revoke GitHub/GitLab personal access tokens, OAuth app grants, deploy "
        "keys and webhooks that Qoderwork could use."
    ),
    (
        "Cancel the Qoderwork subscription and remove its payment method if the "
        "product is no longer covered by another plan."
    ),
    (
        "Rotate any credential pasted into Qoderwork configuration, even if the "
        "local file is now archived."
    ),
    (
        "Import the exported prompts, workflows and memory into the Personal "
        "Agent before deleting the offboarding backup."
    ),
    (
        "Search CI, shell profiles and password managers for Qoderwork-specific "
        "variables and delete them."
    ),
    (
        "Confirm no Qoderwork process, login item, launch agent or auto-update "
        "service remains after the next reboot."
    ),
]


def platform_name() -> str:
    return platform_module.system().lower()


def candidate_roots(home: Path) -> list[Path]:
    system = platform_name()
    roots = [
        home,
        Path("/Applications"),
        Path("/opt"),
        Path("/usr/local"),
    ]
    if system == "darwin":
        roots.extend(
            [
                home / "Applications",
                home / "Library" / "Application Support",
                home / "Library" / "Preferences",
                home / "Library" / "Caches",
                home / "Library" / "Logs",
                home / "Library" / "LaunchAgents",
                home / "Library" / "Saved Application State",
            ]
        )
    elif system == "windows":
        for variable in ("LOCALAPPDATA", "APPDATA", "PROGRAMDATA"):
            value = os.environ.get(variable)
            if value:
                roots.append(Path(value))
        roots.append(Path(os.environ.get("PROGRAMFILES", "C:/Program Files")))
    else:
        roots.extend(
            [
                home / ".config",
                home / ".local" / "share",
                home / ".cache",
                home / ".config" / "autostart",
            ]
        )
    roots.extend([home / ".qoderwork", home / ".qoder", home / ".qoderwork-data"])
    return dedupe([root for root in roots if root.exists()])


def dedupe(paths: Iterable[Path]) -> list[Path]:
    seen: set[str] = set()
    result: list[Path] = []
    for path in paths:
        key = str(path.resolve()) if path.exists() else str(path)
        if key not in seen:
            seen.add(key)
            result.append(path)
    return result


def matches_product(name: str) -> bool:
    lowered = name.lower()
    # The offboarding backup must never discover itself on a second run.
    if lowered in {".qoderwork-offboard", "qoderwork-exit"}:
        return False
    return any(product in lowered for product in PRODUCT_NAMES)


def discover(home: Path) -> list[Path]:
    found: list[Path] = []
    for root in candidate_roots(home):
        if root.is_file() and matches_product(root.name):
            found.append(root)
            continue
        try:
            entries = list(root.iterdir())
        except (PermissionError, OSError):
            continue
        for entry in entries:
            if matches_product(entry.name):
                found.append(entry)
    # A user may keep a versioned install one level below the usual location.
    for base in (Path("/opt"), home / "Applications"):
        if base.exists():
            try:
                for child in base.iterdir():
                    if child.is_dir() and matches_product(child.name):
                        found.append(child)
            except (PermissionError, OSError):
                continue
    return sorted(dedupe(found), key=lambda path: str(path).lower())


def secret_files(paths: Iterable[Path]) -> list[str]:
    result: list[str] = []
    for path in paths:
        if not path.exists():
            continue
        if path.is_file():
            if SECRET_NAME.search(path.name):
                result.append(str(path))
            continue
        try:
            for child in path.rglob("*"):
                if child.is_file() and SECRET_NAME.search(child.name):
                    result.append(str(child))
        except (PermissionError, OSError):
            continue
    return sorted(set(result))


def backup_path_for(source: Path, backup_root: Path, home: Path) -> Path:
    try:
        relative = source.resolve().relative_to(home.resolve())
    except ValueError:
        relative = Path("system") / source.name
    return backup_root / "files" / relative


def export_path(source: Path, backup_path: Path) -> None:
    if backup_path.exists():
        return
    backup_path.parent.mkdir(parents=True, exist_ok=True)
    if source.is_dir() and not source.is_symlink():
        shutil.copytree(source, backup_path, symlinks=True)
    else:
        shutil.copy2(source, backup_path, follow_symlinks=False)


def remove_path(source: Path, backup_path: Path) -> None:
    if source.is_dir() and not source.is_symlink():
        shutil.rmtree(source)
    else:
        source.unlink()
    if not backup_path.exists():
        # A later scan after the move must not look like data loss.
        backup_path.parent.mkdir(parents=True, exist_ok=True)
        backup_path.write_text(
            "Source was removed without a backup copy.\n", encoding="utf-8"
        )


def write_reports(
    report: dict[str, object],
    backup_root: Path,
    secrets: list[str],
) -> tuple[Path, Path]:
    backup_root.mkdir(parents=True, exist_ok=True)
    json_path = backup_root / "offboard-report.json"
    markdown_path = backup_root / "offboard-report.md"
    json_path.write_text(json.dumps(report, indent=2, sort_keys=True), encoding="utf-8")

    lines = [
        "# Qoderwork offboarding report",
        "",
        f"- Generated: {report['generated_at']}",
        f"- Platform: {report['platform']}",
        f"- Mode: {'apply' if report['apply'] else 'dry-run'}",
        f"- Backup: `{backup_root}`",
        "",
        "## Discovered paths",
        "",
    ]
    items = report.get("items") or []
    if not items:
        lines.append("No Qoderwork application, configuration or cache was found.")
    for item in items:
        lines.append(
            f"- `{item['path']}` — {item['kind']} — {item['action']}"
            + (f" — `{item['backup']}`" if item.get("backup") else "")
            + (f" — {item['error']}" if item.get("error") else "")
        )
    lines.extend(["", "## Credential-bearing files", ""])
    if secrets:
        for secret in secrets:
            lines.append(f"- `{secret}`")
        lines.append("")
        lines.append("Values were deliberately not read or printed.")
    else:
        lines.append("No filename matched the credential patterns.")
    lines.extend(["", "## Manual revocations", ""])
    for step in MANUAL_STEPS:
        lines.append(f"- [ ] {step}")
    lines.extend(
        [
            "",
            "Local removal does not revoke anything held by the vendor or a Git host.",
            "Complete the checklist above before deleting the backup.",
            "",
        ]
    )
    markdown_path.write_text("\n".join(lines), encoding="utf-8")
    return json_path, markdown_path


def run(home: Path, backup_root: Path, apply: bool) -> tuple[dict[str, object], list[str]]:
    discovered = [
        path
        for path in discover(home)
        if path != backup_root and backup_root not in path.parents
    ]
    secrets = secret_files(discovered)
    items: list[dict[str, object]] = []
    for source in discovered:
        backup_path = backup_path_for(source, backup_root, home)
        item: dict[str, object] = {
            "path": str(source),
            "kind": "directory" if source.is_dir() else "file",
            "action": "found",
            "backup": str(backup_path),
        }
        try:
            export_path(source, backup_path)
            item["action"] = "exported"
            if apply:
                remove_path(source, backup_path)
                item["action"] = "removed"
        except (PermissionError, OSError, shutil.Error) as error:
            item["action"] = "failed"
            item["error"] = str(error)
        items.append(item)
    report: dict[str, object] = {
        "generated_at": datetime.now(UTC).isoformat(),
        "platform": platform_name(),
        "apply": apply,
        "backup": str(backup_root),
        "items": items,
        "credentials": secrets,
        "manual_steps": MANUAL_STEPS,
    }
    return report, secrets


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--apply",
        action="store_true",
        help="export and then move the discovered paths out of their active location",
    )
    parser.add_argument(
        "--backup-dir",
        type=Path,
        default=None,
        help="backup root, default ~/.qoderwork-offboard",
    )
    parser.add_argument(
        "--home",
        type=Path,
        default=None,
        help="override the home directory, useful for a managed account or test",
    )
    args = parser.parse_args()
    home = (args.home or Path.home()).expanduser().resolve()
    backup_root = (
        args.backup_dir
        or home / ".qoderwork-offboard" / datetime.now().strftime("%Y%m%d-%H%M%S")
    ).expanduser()
    report, secrets = run(home, backup_root, args.apply)
    json_path, markdown_path = write_reports(report, backup_root, secrets)
    print(f"mode={'apply' if args.apply else 'dry-run'}")
    print(f"discovered={len(report['items'])} credentials={len(secrets)}")
    print(f"report={json_path}")
    print(f"report={markdown_path}")
    failed = [item for item in report["items"] if item["action"] == "failed"]
    if failed:
        for item in failed:
            print(f"failed: {item['path']}: {item['error']}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
