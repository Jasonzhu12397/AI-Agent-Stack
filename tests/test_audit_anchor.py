"""Tests for externally anchored audit checkpoints."""

from __future__ import annotations

import hashlib
import json
import stat
from pathlib import Path

import pytest

from packages.audit_anchor import (
    AuditAnchorError,
    AuditIntegrityError,
    capture,
    check,
    normalize_base_url,
)
from tools.audit_anchor import read_secret_file, write_checkpoint


def _hash(label: str) -> str:
    return hashlib.sha256(label.encode("utf-8")).hexdigest()


class FakeApi:
    def __init__(self) -> None:
        self.head = _hash("event-3")
        self.count = 3
        self.valid = True
        self.page_hash = _hash("event-3")
        self.calls: list[str] = []

    def __call__(self, base_url: str, path: str) -> dict:
        assert base_url == "https://console.example.com"
        self.calls.append(path)
        if path.endswith("/verify/"):
            return {
                "valid": self.valid,
                "verified_count": self.count,
                "head_hash": self.head,
                "invalid_event_id": None if self.valid else "event-2",
            }
        assert "/audit-events/" in path
        return {
            "count": self.count,
            "results": [{"event_hash": self.page_hash}],
        }


def _checkpoint(api: FakeApi, key: bytes | None = b"anchor-key-material") -> dict:
    return capture(
        api,
        "https://console.example.com",
        "tenant",
        "tenant-1",
        "2026-12-06T00:00:00Z",
        key,
    )


def test_capture_then_check_reports_unchanged_chain() -> None:
    api = FakeApi()
    checkpoint = _checkpoint(api)
    assert checkpoint["schema"] == "ai-agent-stack-audit-checkpoint/v1"
    assert checkpoint["head_hash"] == api.head
    assert checkpoint["verified_count"] == 3
    assert len(checkpoint["hmac_sha256"]) == 64

    report = check(api, checkpoint, b"anchor-key-material")
    assert report["status"] == "UNCHANGED"
    assert report["current_count"] == 3


def test_check_locates_the_captured_prefix_after_append() -> None:
    api = FakeApi()
    checkpoint = _checkpoint(api)
    api.count = 4
    api.head = _hash("event-4")
    api.page_hash = _hash("event-3")

    report = check(api, checkpoint, b"anchor-key-material")
    assert report["status"] == "ADVANCED"
    assert report["appended_count"] == 1
    assert report["checkpoint_head"] == _hash("event-3")
    assert api.calls[-1].endswith("?limit=1&offset=1")


def test_prefix_replacement_is_an_integrity_failure() -> None:
    api = FakeApi()
    checkpoint = _checkpoint(api)
    api.count = 4
    api.head = _hash("event-4")
    api.page_hash = _hash("replacement-at-position-3")

    with pytest.raises(AuditIntegrityError) as caught:
        check(api, checkpoint, b"anchor-key-material")
    assert caught.value.code == "PREFIX_MISMATCH"


def test_tail_deletion_is_an_integrity_failure() -> None:
    api = FakeApi()
    checkpoint = _checkpoint(api)
    api.count = 2
    api.head = _hash("event-2")

    with pytest.raises(AuditIntegrityError) as caught:
        check(api, checkpoint, b"anchor-key-material")
    assert caught.value.code == "TRUNCATED"
    assert caught.value.details["checkpoint_count"] == 3


def test_same_length_rewrite_is_an_integrity_failure() -> None:
    api = FakeApi()
    checkpoint = _checkpoint(api)
    api.head = _hash("rewritten-head")

    with pytest.raises(AuditIntegrityError) as caught:
        check(api, checkpoint, b"anchor-key-material")
    assert caught.value.code == "REWRITTEN"


def test_tampered_checkpoint_is_rejected_before_calling_the_api() -> None:
    api = FakeApi()
    checkpoint = _checkpoint(api)
    checkpoint["verified_count"] = 2

    with pytest.raises(AuditIntegrityError) as caught:
        check(api, checkpoint, b"anchor-key-material")
    assert caught.value.code == "CHECKPOINT_TAMPERED"
    assert api.calls == [
        "/api/v1/tenants/tenant-1/audit-events/verify/"
    ]


def test_signed_checkpoint_requires_a_key_and_unsigned_checkpoint_rejects_one() -> None:
    api = FakeApi()
    signed = _checkpoint(api)
    with pytest.raises(AuditIntegrityError) as caught:
        check(api, signed, None)
    assert caught.value.code == "SIGNING_KEY_REQUIRED"

    unsigned = _checkpoint(api, key=None)
    with pytest.raises(AuditIntegrityError) as caught:
        check(api, unsigned, b"anchor-key-material")
    assert caught.value.code == "CHECKPOINT_UNSIGNED"


def test_invalid_chain_and_empty_chain_are_not_captured() -> None:
    api = FakeApi()
    api.valid = False
    with pytest.raises(AuditIntegrityError) as caught:
        _checkpoint(api)
    assert caught.value.code == "INVALID_CHAIN"

    api.valid = True
    api.count = 0
    api.head = ""
    with pytest.raises(AuditAnchorError):
        _checkpoint(api)


def test_base_url_policy_rejects_credentials_paths_and_public_http() -> None:
    assert normalize_base_url("http://127.0.0.1:18080/") == "http://127.0.0.1:18080"
    assert normalize_base_url("https://console.example.com/") == "https://console.example.com"
    for value in (
        "http://console.example.com",
        "https://user:secret@console.example.com",
        "https://console.example.com/api",
        "https://console.example.com/?tenant=1",
    ):
        with pytest.raises(AuditAnchorError):
            normalize_base_url(value)


def test_checkpoint_is_written_atomically_with_owner_only_permissions(tmp_path: Path) -> None:
    payload = {"schema": "ai-agent-stack-audit-checkpoint/v1", "scope": "global"}
    target = tmp_path / "audit-checkpoint.json"
    write_checkpoint(target, payload, force=False)
    assert stat.S_IMODE(target.stat().st_mode) == 0o600
    assert json.loads(target.read_text(encoding="utf-8")) == payload

    with pytest.raises(AuditAnchorError):
        write_checkpoint(target, {"status": "changed"}, force=False)
    write_checkpoint(target, {"status": "changed"}, force=True)
    assert json.loads(target.read_text(encoding="utf-8")) == {"status": "changed"}


def test_secret_files_must_be_small_regular_and_private(tmp_path: Path) -> None:
    secret = tmp_path / "session-token"
    secret.write_text("token-value", encoding="utf-8")
    secret.chmod(0o600)
    assert read_secret_file(secret, "Session token") == b"token-value"

    secret.chmod(0o644)
    with pytest.raises(AuditAnchorError):
        read_secret_file(secret, "Session token")

    secret.chmod(0o600)
    with pytest.raises(AuditAnchorError):
        read_secret_file(tmp_path, "Session token")


def test_http_fetcher_sends_the_session_header_and_refuses_redirects() -> None:
    from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
    from threading import Thread

    from tools.audit_anchor import _http_fetcher

    seen: list[tuple[str, str]] = []

    class Handler(BaseHTTPRequestHandler):
        def do_GET(self):  # noqa: N802
            seen.append((self.path, self.headers.get("X-Session-Token", "")))
            if self.path == "/redirect":
                self.send_response(302)
                self.send_header("Location", "/verify")
                self.end_headers()
                return
            if self.path == "/text":
                body = b"not json"
                self.send_response(200)
                self.send_header("Content-Type", "text/plain")
            else:
                body = json.dumps(
                    {"valid": True, "verified_count": 1, "head_hash": _hash("one")}
                ).encode("utf-8")
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def log_message(self, *_args):
            return

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    thread = Thread(target=server.serve_forever, daemon=True)
    thread.start()
    base = f"http://127.0.0.1:{server.server_address[1]}"
    try:
        fetch = _http_fetcher("secret-token")
        assert fetch(base, "/verify")["verified_count"] == 1
        assert seen[-1] == ("/verify", "secret-token")
        with pytest.raises(AuditAnchorError):
            fetch(base, "/redirect")
        with pytest.raises(AuditAnchorError):
            fetch(base, "/text")
    finally:
        server.shutdown()
        server.server_close()
        thread.join(timeout=5)
