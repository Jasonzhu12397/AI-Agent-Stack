#!/usr/bin/env python3
"""Provision reviewed node bundles into an appliance image."""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from packages.node_image_bundles import install_archive, install_lockfile, verify_root


def main() -> int:
    parser = argparse.ArgumentParser(prog="node-image-bundles")
    parser.add_argument("--root", default="/opt/ai-agent-stack/node-files")
    sub = parser.add_subparsers(dest="command", required=True)
    install = sub.add_parser("install", help="Install one archive or a lockfile")
    install.add_argument("--archive")
    install.add_argument("--sha256")
    install.add_argument("--lockfile")
    sub.add_parser("verify", help="Verify the installed image layout")
    sub.add_parser("list", help="List installed bundle digests")
    args = parser.parse_args()
    root = Path(args.root)
    if args.command == "install":
        if args.lockfile:
            records = install_lockfile(root, args.lockfile)
        elif args.archive and args.sha256:
            records = [install_archive(root, args.archive, args.sha256)]
        else:
            parser.error("install needs --lockfile or both --archive and --sha256")
        print(json.dumps({"count": len(records), "bundles": records}, indent=2))
        return 0
    report = verify_root(root)
    print(json.dumps(report, indent=2))
    return 0 if not report["invalid"] else 1


if __name__ == "__main__":
    sys.exit(main())
