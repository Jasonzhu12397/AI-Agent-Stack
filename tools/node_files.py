#!/usr/bin/env python3
"""Inspect and dry-run an EPH or target node `/node_files` bundle."""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from packages.node_files_runner import NodeFilesError, execute, inspect_bundle


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=("inspect", "dry-run"))
    parser.add_argument("--bundle", required=True, help="Node files directory")
    parser.add_argument("--manifest", default=None, help="Manifest file inside the bundle")
    parser.add_argument("--json-out", default=None, help="Write the result to this file")
    parser.add_argument(
        "--auto-discover",
        action="store_true",
        help="Allow dry-run to infer stages from recognizable script names",
    )
    arguments = parser.parse_args()
    payload = {"bundle_dir": arguments.bundle}
    if arguments.manifest:
        payload["manifest"] = arguments.manifest
    try:
        if arguments.command == "inspect":
            result = inspect_bundle(payload)
        else:
            payload["dry_run"] = True
            payload["auto_discover"] = arguments.auto_discover
            result = execute(payload)
    except NodeFilesError as exc:
        result = {
            "status": "failed",
            "error_code": exc.code,
            "detail": exc.detail,
            "side_effects": False,
        }
    text = json.dumps(result, indent=2, sort_keys=True)
    if arguments.json_out:
        Path(arguments.json_out).write_text(text + "\n", encoding="utf-8")
    print(text)
    return 0 if result.get("status") in ("succeeded", "planned") else 1


if __name__ == "__main__":
    raise SystemExit(main())
