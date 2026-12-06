"""External checkpoints for the platform audit hash chains.

The database chain is tamper-evident only while its head hash is known outside
the database. This module captures a signed checkpoint and later proves that the
captured prefix still occupies its original position in the chain. It detects
tail deletion, same-length rewrites and prefix replacement without needing a
full chain export.
"""

from __future__ import annotations

import hashlib
import hmac
import json
from collections.abc import Callable
from dataclasses import dataclass
from typing import Any
from urllib.parse import quote, urlsplit

SCHEMA = "ai-agent-stack-audit-checkpoint/v1"
SCOPES = ("tenant", "global")
_FETCHER = Callable[[str, str], dict[str, Any]]


class AuditAnchorError(Exception):
    """Operational or validation failure that is not an integrity alert."""


class AuditIntegrityError(AuditAnchorError):
    """The live chain no longer matches the captured checkpoint."""

    def __init__(self, code: str, message: str, details: dict[str, Any]) -> None:
        super().__init__(message)
        self.code = code
        self.details = details


@dataclass(frozen=True)
class Checkpoint:
    schema: str
    scope: str
    tenant_id: str | None
    base_url: str
    head_hash: str
    verified_count: int
    captured_at: str
    hmac_sha256: str | None

    @classmethod
    def from_mapping(cls, value: dict[str, Any]) -> Checkpoint:
        schema = value.get("schema")
        if schema != SCHEMA:
            raise AuditAnchorError(
                f"Unsupported checkpoint schema: {schema!r}; expected {SCHEMA!r}."
            )
        scope = value.get("scope")
        if scope not in SCOPES:
            raise AuditAnchorError(f"Checkpoint scope must be one of {SCOPES}.")
        tenant_id = value.get("tenant_id")
        if scope == "tenant":
            if not isinstance(tenant_id, str) or not tenant_id.strip():
                raise AuditAnchorError("A tenant checkpoint requires tenant_id.")
        elif tenant_id is not None:
            raise AuditAnchorError("A global checkpoint must not carry tenant_id.")
        base_url = value.get("base_url")
        if not isinstance(base_url, str) or not base_url:
            raise AuditAnchorError("Checkpoint base_url is missing.")
        head_hash = value.get("head_hash")
        if not isinstance(head_hash, str) or len(head_hash) != 64:
            raise AuditAnchorError("Checkpoint head_hash must be a 64-character hash.")
        try:
            int(head_hash, 16)
        except ValueError as error:
            raise AuditAnchorError("Checkpoint head_hash must be hexadecimal.") from error
        verified_count = value.get("verified_count")
        if not isinstance(verified_count, int) or verified_count < 1:
            raise AuditAnchorError("Checkpoint verified_count must be a positive integer.")
        captured_at = value.get("captured_at")
        if not isinstance(captured_at, str) or not captured_at:
            raise AuditAnchorError("Checkpoint captured_at is missing.")
        signature = value.get("hmac_sha256")
        if signature is not None and not isinstance(signature, str):
            raise AuditAnchorError("Checkpoint hmac_sha256 must be a string or null.")
        return cls(
            schema=schema,
            scope=scope,
            tenant_id=tenant_id,
            base_url=base_url,
            head_hash=head_hash,
            verified_count=verified_count,
            captured_at=captured_at,
            hmac_sha256=signature,
        )

    def unsigned_mapping(self) -> dict[str, Any]:
        return {
            "schema": self.schema,
            "scope": self.scope,
            "tenant_id": self.tenant_id,
            "base_url": self.base_url,
            "head_hash": self.head_hash,
            "verified_count": self.verified_count,
            "captured_at": self.captured_at,
        }

    def to_mapping(self) -> dict[str, Any]:
        payload = self.unsigned_mapping()
        if self.hmac_sha256:
            payload["hmac_sha256"] = self.hmac_sha256
        return payload


def normalize_base_url(value: str) -> str:
    """Return a loopback-or-HTTPS base URL without credentials or query data."""
    parts = urlsplit(value)
    if parts.username or parts.password:
        raise AuditAnchorError("base_url must not embed credentials.")
    if parts.query or parts.fragment:
        raise AuditAnchorError("base_url must not contain a query or fragment.")
    if parts.path not in ("", "/"):
        raise AuditAnchorError("base_url must not contain a path.")
    host = (parts.hostname or "").lower()
    if not host:
        raise AuditAnchorError("base_url must include a hostname.")
    if parts.scheme == "https":
        pass
    elif parts.scheme == "http" and host in {"127.0.0.1", "::1", "localhost"}:
        pass
    else:
        raise AuditAnchorError("base_url must use HTTPS; HTTP is allowed only on loopback.")
    return f"{parts.scheme}://{parts.netloc}".rstrip("/")


def verify_path(scope: str, tenant_id: str | None) -> str:
    if scope == "global":
        return "/api/v1/audit-events/global/verify/"
    if not tenant_id:
        raise AuditAnchorError("A tenant scope requires tenant_id.")
    return f"/api/v1/tenants/{quote(tenant_id, safe='')}/audit-events/verify/"


def list_path(scope: str, tenant_id: str | None, offset: int) -> str:
    if offset < 0:
        raise AuditAnchorError("offset must be non-negative.")
    if scope == "global":
        prefix = "/api/v1/audit-events/global/"
    else:
        if not tenant_id:
            raise AuditAnchorError("A tenant scope requires tenant_id.")
        prefix = f"/api/v1/tenants/{quote(tenant_id, safe='')}/audit-events/"
    return f"{prefix}?limit=1&offset={offset}"


def canonical_bytes(payload: dict[str, Any]) -> bytes:
    return json.dumps(
        payload,
        sort_keys=True,
        separators=(",", ":"),
        ensure_ascii=False,
    ).encode("utf-8")


def sign_payload(payload: dict[str, Any], key: bytes) -> str:
    if not key:
        raise AuditAnchorError("Signing key must not be empty.")
    return hmac.new(key, canonical_bytes(payload), hashlib.sha256).hexdigest()


def _read_verify(response: dict[str, Any]) -> tuple[str, int]:
    if response.get("valid") is not True:
        raise AuditIntegrityError(
            "INVALID_CHAIN",
            "The server reports an invalid audit hash chain.",
            {"invalid_event_id": response.get("invalid_event_id")},
        )
    head_hash = response.get("head_hash")
    verified_count = response.get("verified_count")
    if not isinstance(head_hash, str) or len(head_hash) != 64:
        raise AuditAnchorError("Verification response has no usable head_hash.")
    if not isinstance(verified_count, int) or verified_count < 1:
        raise AuditAnchorError("Verification response has no positive verified_count.")
    return head_hash, verified_count


def capture(
    fetcher: _FETCHER,
    base_url: str,
    scope: str,
    tenant_id: str | None,
    captured_at: str,
    key: bytes | None = None,
) -> dict[str, Any]:
    """Capture the current verified chain head into a signed checkpoint."""
    base = normalize_base_url(base_url)
    if scope not in SCOPES:
        raise AuditAnchorError(f"scope must be one of {SCOPES}.")
    if scope == "tenant" and not tenant_id:
        raise AuditAnchorError("A tenant scope requires tenant_id.")
    if scope == "global" and tenant_id:
        raise AuditAnchorError("A global scope must not carry tenant_id.")
    response = fetcher(base, verify_path(scope, tenant_id))
    head_hash, verified_count = _read_verify(response)
    unsigned = {
        "schema": SCHEMA,
        "scope": scope,
        "tenant_id": tenant_id,
        "base_url": base,
        "head_hash": head_hash,
        "verified_count": verified_count,
        "captured_at": captured_at,
    }
    return Checkpoint(
        schema=SCHEMA,
        scope=scope,
        tenant_id=tenant_id,
        base_url=base,
        head_hash=head_hash,
        verified_count=verified_count,
        captured_at=captured_at,
        hmac_sha256=sign_payload(unsigned, key) if key else None,
    ).to_mapping()


def _authenticate_checkpoint(checkpoint: Checkpoint, key: bytes | None) -> None:
    if checkpoint.hmac_sha256 and key is None:
        raise AuditIntegrityError(
            "SIGNING_KEY_REQUIRED",
            "Checkpoint is signed but no signing key was supplied.",
            {},
        )
    if key is not None and not checkpoint.hmac_sha256:
        raise AuditIntegrityError(
            "CHECKPOINT_UNSIGNED",
            "A signing key was supplied but the checkpoint is unsigned.",
            {},
        )
    if key is not None and checkpoint.hmac_sha256:
        expected = sign_payload(checkpoint.unsigned_mapping(), key)
        if not hmac.compare_digest(expected, checkpoint.hmac_sha256):
            raise AuditIntegrityError(
                "CHECKPOINT_TAMPERED",
                "Checkpoint HMAC does not match its contents.",
                {},
            )


def check(
    fetcher: _FETCHER,
    checkpoint_value: dict[str, Any],
    key: bytes | None = None,
    base_url: str | None = None,
) -> dict[str, Any]:
    """Compare the live chain with a checkpoint and locate the captured prefix."""
    checkpoint = Checkpoint.from_mapping(checkpoint_value)
    _authenticate_checkpoint(checkpoint, key)
    base = normalize_base_url(base_url or checkpoint.base_url)
    if base != checkpoint.base_url:
        raise AuditAnchorError("Checkpoint base_url does not match the requested endpoint.")
    current_head, current_count = _read_verify(
        fetcher(base, verify_path(checkpoint.scope, checkpoint.tenant_id))
    )
    if current_count < checkpoint.verified_count:
        raise AuditIntegrityError(
            "TRUNCATED",
            "The live chain is shorter than the captured checkpoint; tail events may be deleted.",
            {
                "checkpoint_count": checkpoint.verified_count,
                "current_count": current_count,
                "checkpoint_head": checkpoint.head_hash,
                "current_head": current_head,
            },
        )
    if current_count == checkpoint.verified_count:
        if not hmac.compare_digest(current_head, checkpoint.head_hash):
            raise AuditIntegrityError(
                "REWRITTEN",
                "The chain length matches but the head hash changed; the chain was rewritten.",
                {
                    "checkpoint_count": checkpoint.verified_count,
                    "checkpoint_head": checkpoint.head_hash,
                    "current_head": current_head,
                },
            )
        return {
            "status": "UNCHANGED",
            "checkpoint_count": checkpoint.verified_count,
            "current_count": current_count,
            "head_hash": current_head,
        }
    offset = current_count - checkpoint.verified_count
    page = fetcher(base, list_path(checkpoint.scope, checkpoint.tenant_id, offset))
    results = page.get("results")
    if not isinstance(results, list) or len(results) != 1:
        raise AuditAnchorError("Historical lookup returned no unique event.")
    event = results[0]
    if not isinstance(event, dict):
        raise AuditAnchorError("Historical lookup returned a malformed event.")
    stored_hash = event.get("event_hash")
    if not isinstance(stored_hash, str) or not hmac.compare_digest(
        stored_hash, checkpoint.head_hash
    ):
        raise AuditIntegrityError(
            "PREFIX_MISMATCH",
            "The checkpoint head no longer occupies its original chain position.",
            {
                "checkpoint_count": checkpoint.verified_count,
                "current_count": current_count,
                "checkpoint_head": checkpoint.head_hash,
                "event_at_checkpoint_position": stored_hash,
                "offset": offset,
            },
        )
    return {
        "status": "ADVANCED",
        "checkpoint_count": checkpoint.verified_count,
        "current_count": current_count,
        "appended_count": current_count - checkpoint.verified_count,
        "checkpoint_head": checkpoint.head_hash,
        "head_hash": current_head,
    }
