#!/usr/bin/env python3
"""Capture and verify external checkpoints for the audit hash chains."""

from __future__ import annotations

import argparse
import json
import os
import stat
import sys
import tempfile
from collections.abc import Callable
from datetime import UTC, datetime
from pathlib import Path
from urllib.error import HTTPError, URLError
from urllib.request import (
    HTTPRedirectHandler,
    HTTPSHandler,
    ProxyHandler,
    Request,
    build_opener,
)

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from packages.audit_anchor import (
    AuditAnchorError,
    AuditIntegrityError,
    capture,
    check,
    normalize_base_url,
)

MAX_RESPONSE_BYTES = 2 * 1024 * 1024
MAX_SECRET_BYTES = 4096
REQUEST_TIMEOUT_SECONDS = 30


class _NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):  # noqa: D401
        raise AuditAnchorError("Redirect refused while calling the audit API.")


def read_secret_file(path: Path, label: str) -> bytes:
    """Read a small secret from a regular file that is not group/world readable."""
    try:
        info = path.stat()
    except FileNotFoundError as error:
        raise AuditAnchorError(f"{label} file does not exist: {path}") from error
    if not stat.S_ISREG(info.st_mode):
        raise AuditAnchorError(f"{label} must be a regular file: {path}")
    if info.st_size > MAX_SECRET_BYTES:
        raise AuditAnchorError(f"{label} file is larger than {MAX_SECRET_BYTES} bytes.")
    if info.st_mode & 0o077:
        raise AuditAnchorError(f"{label} must not be group/world readable: {path}")
    value = path.read_bytes().strip()
    if not value:
        raise AuditAnchorError(f"{label} file is empty: {path}")
    return value


def _http_fetcher(session_token: str) -> Callable[[str, str], dict]:
    opener = build_opener(
        ProxyHandler({}),
        _NoRedirect(),
        HTTPSHandler(),
    )

    def fetch(base_url: str, path: str) -> dict:
        request = Request(
            f"{normalize_base_url(base_url)}{path}",
            headers={
                "Accept": "application/json",
                "X-Session-Token": session_token,
                "User-Agent": "ai-agent-stack-audit-anchor/1",
            },
            method="GET",
        )
        try:
            with opener.open(request, timeout=REQUEST_TIMEOUT_SECONDS) as response:
                if response.status != 200:
                    raise AuditAnchorError(
                        f"Audit API returned HTTP {response.status}."
                    )
                content_type = response.headers.get("Content-Type", "")
                if not content_type.lower().startswith("application/json"):
                    raise AuditAnchorError(
                        "Audit API returned a non-JSON content type."
                    )
                body = response.read(MAX_RESPONSE_BYTES + 1)
        except HTTPError as error:
            raise AuditAnchorError(
                f"Audit API returned HTTP {error.code} for {path}."
            ) from error
        except URLError as error:
            raise AuditAnchorError(f"Audit API is unreachable: {error.reason}") from error
        if len(body) > MAX_RESPONSE_BYTES:
            raise AuditAnchorError("Audit API response exceeded the 2 MiB limit.")
        try:
            payload = json.loads(body)
        except json.JSONDecodeError as error:
            raise AuditAnchorError("Audit API returned malformed JSON.") from error
        if not isinstance(payload, dict):
            raise AuditAnchorError("Audit API returned a non-object JSON value.")
        return payload

    return fetch


def write_checkpoint(path: Path, payload: dict, force: bool) -> None:
    """Atomically write a checkpoint with owner-only permissions."""
    if path.exists() and not force:
        raise AuditAnchorError(
            f"Checkpoint already exists: {path}; pass --force to replace it."
        )
    parent = path.parent
    if not parent.is_dir():
        raise AuditAnchorError(f"Checkpoint directory does not exist: {parent}")
    data = json.dumps(payload, indent=2, sort_keys=True, ensure_ascii=False) + "\n"
    descriptor, temporary = tempfile.mkstemp(
        dir=parent, prefix=".audit-checkpoint-", suffix=".tmp"
    )
    try:
        os.fchmod(descriptor, 0o600)
        with os.fdopen(descriptor, "w", encoding="utf-8") as handle:
            descriptor = -1
            handle.write(data)
            handle.flush()
            os.fsync(handle.fileno())
        os.replace(temporary, path)
        directory = os.open(parent, os.O_RDONLY)
        try:
            os.fsync(directory)
        finally:
            os.close(directory)
    finally:
        if descriptor >= 0:
            os.close(descriptor)
        try:
            os.unlink(temporary)
        except FileNotFoundError:
            pass


def _session_token(args: argparse.Namespace) -> str:
    if args.session_token_file:
        return read_secret_file(Path(args.session_token_file), "Session token").decode(
            "utf-8"
        )
    token = os.environ.get("AUDIT_SESSION_TOKEN", "").strip()
    if not token:
        raise AuditAnchorError(
            "Supply --session-token-file or AUDIT_SESSION_TOKEN."
        )
    return token


def _signing_key(args: argparse.Namespace) -> bytes | None:
    if args.key_file:
        return read_secret_file(Path(args.key_file), "Signing key")
    key_path = os.environ.get("AUDIT_ANCHOR_KEY_FILE", "").strip()
    if key_path:
        return read_secret_file(Path(key_path), "Signing key")
    return None


def _parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(prog="audit-anchor")
    sub = parser.add_subparsers(dest="command", required=True)

    capture_parser = sub.add_parser("capture", help="Capture the current chain head")
    capture_parser.add_argument("--base-url", required=True)
    capture_parser.add_argument("--scope", choices=("tenant", "global"), required=True)
    capture_parser.add_argument("--tenant-id")
    capture_parser.add_argument("--session-token-file")
    capture_parser.add_argument("--key-file")
    capture_parser.add_argument("--output", required=True)
    capture_parser.add_argument("--force", action="store_true")

    check_parser = sub.add_parser("check", help="Verify a checkpoint against the live chain")
    check_parser.add_argument("--checkpoint", required=True)
    check_parser.add_argument("--base-url")
    check_parser.add_argument("--session-token-file")
    check_parser.add_argument("--key-file")
    return parser


def _load_checkpoint(path: Path) -> dict:
    try:
        value = json.loads(path.read_text(encoding="utf-8"))
    except FileNotFoundError as error:
        raise AuditAnchorError(f"Checkpoint does not exist: {path}") from error
    except json.JSONDecodeError as error:
        raise AuditAnchorError("Checkpoint is not valid JSON.") from error
    if not isinstance(value, dict):
        raise AuditAnchorError("Checkpoint must be a JSON object.")
    return value


def main(argv: list[str] | None = None) -> int:
    args = _parser().parse_args(argv)
    try:
        if args.command == "capture":
            if args.scope == "tenant" and not args.tenant_id:
                raise AuditAnchorError("Tenant scope requires --tenant-id.")
            if args.scope == "global" and args.tenant_id:
                raise AuditAnchorError("Global scope must not carry --tenant-id.")
            token = _session_token(args)
            report = capture(
                _http_fetcher(token),
                args.base_url,
                args.scope,
                args.tenant_id,
                datetime.now(UTC).isoformat().replace("+00:00", "Z"),
                _signing_key(args),
            )
            write_checkpoint(Path(args.output), report, args.force)
            print(json.dumps({"status": "CAPTURED", **report}, indent=2, sort_keys=True))
            return 0
        token = _session_token(args)
        report = check(
            _http_fetcher(token),
            _load_checkpoint(Path(args.checkpoint)),
            _signing_key(args),
            args.base_url,
        )
        print(json.dumps(report, indent=2, sort_keys=True))
        return 0
    except AuditIntegrityError as error:
        print(
            json.dumps(
                {
                    "status": "FAILED",
                    "code": error.code,
                    "message": str(error),
                    "details": error.details,
                },
                indent=2,
                sort_keys=True,
            )
        )
        return 2
    except AuditAnchorError as error:
        print(f"audit-anchor: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
