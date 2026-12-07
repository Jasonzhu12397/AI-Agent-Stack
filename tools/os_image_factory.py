#!/usr/bin/env python3
"""Plan, fetch, build and verify the offline OS image profiles."""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

from packages.os_image_factory import (  # noqa: E402
    ASSETS_DIR,
    IMAGES_PATH,
    OUTPUT_DIR,
    PROFILES_PATH,
    OsImageError,
    build_image,
    build_plan,
    fetch_assets,
    load_images,
    load_profiles,
    release_manifest,
    render_postflight_script,
)

DEFAULT_PROFILE = "target-node"


def parser() -> argparse.ArgumentParser:
    result = argparse.ArgumentParser(description=__doc__)
    subcommands = result.add_subparsers(dest="action", required=True)
    for action in ("list", "plan", "fetch", "build", "verify", "postflight"):
        command = subcommands.add_parser(action)
        command.add_argument("--profile", default=DEFAULT_PROFILE)
        command.add_argument("--profiles", type=Path, default=PROFILES_PATH)
        command.add_argument("--images", type=Path, default=IMAGES_PATH)
        command.add_argument("--assets-dir", type=Path, default=ASSETS_DIR)
        command.add_argument("--lock", type=Path, default=ASSETS_DIR / "lock.json")
        command.add_argument("--output-dir", type=Path, default=OUTPUT_DIR)
        if action == "verify":
            command.add_argument("--artifact", type=Path, required=True)
    return result


def main(argv: list[str] | None = None) -> int:
    arguments = parser().parse_args(argv)
    try:
        if arguments.action == "list":
            document = load_profiles(arguments.profiles, load_images(arguments.images))
            payload = {
                "default_profile": document["default_profile"],
                "profiles": {
                    name: {
                        "kind": profile["kind"],
                        "builder": profile["builder"],
                        "artifact": profile["artifact"],
                    }
                    for name, profile in document["profiles"].items()
                },
            }
        elif arguments.action == "plan":
            payload = build_plan(
                arguments.profile,
                profiles_path=arguments.profiles,
                images_path=arguments.images,
            )
        elif arguments.action == "fetch":
            payload = fetch_assets(
                arguments.profile,
                lock_path=arguments.lock,
                assets_dir=arguments.assets_dir,
                profiles_path=arguments.profiles,
                images_path=arguments.images,
            )
        elif arguments.action == "build":
            payload = build_image(
                arguments.profile,
                lock_path=arguments.lock,
                output_dir=arguments.output_dir,
                profiles_path=arguments.profiles,
                images_path=arguments.images,
            )
        elif arguments.action == "verify":
            payload = release_manifest(
                arguments.profile,
                arguments.artifact,
                profiles_path=arguments.profiles,
                images_path=arguments.images,
            )
        else:
            document = load_profiles(arguments.profiles, load_images(arguments.images))
            profile = document["profiles"][arguments.profile]
            print(render_postflight_script(profile), end="")
            return 0
    except OsImageError as exc:
        print(str(exc), file=sys.stderr)
        return 1
    print(json.dumps({"status": "ok", "action": arguments.action, "result": payload}, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
