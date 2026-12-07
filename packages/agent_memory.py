"""Durable experience memory and learned repair hints for node agents.

The Agent is not a stateless command runner: every node stage attempt is
recorded with a stable failure signature, successful repairs are learned by
signature, and later runs can recall what actually worked on this host before.
The store is local SQLite, so it survives Agent restarts and never leaves the
machine.
"""

from __future__ import annotations

import hashlib
import os
import re
import sqlite3
import uuid
from datetime import UTC, datetime
from pathlib import Path
from typing import Any

MEMORY_ENV = "AGENT_MEMORY_DIR"
DEFAULT_MEMORY_ROOT = "/var/lib/ai-agent-stack/agent-memory"
MAX_EXPERIENCES = 5_000
MAX_FIXES = 2_000
MAX_TEXT = 8_192
AGENT_NAME = re.compile(r"^[a-z][a-z0-9_-]{0,31}$")
TIMESTAMP = re.compile(r"\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:\d{2})?")
ADDRESS = re.compile(r"0x[0-9a-f]{6,}")
UUID_TEXT = re.compile(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}", re.I)
PID_TEXT = re.compile(r"(?:pid|PID)\s*[:=]?\s*\d+")


class AgentMemoryError(Exception):
    def __init__(self, code: str, detail: str = "") -> None:
        super().__init__(code)
        self.code = code
        self.detail = detail


def _root() -> Path:
    root = Path(os.environ.get(MEMORY_ENV, DEFAULT_MEMORY_ROOT))
    root.mkdir(parents=True, exist_ok=True)
    return root


def _validate_agent(agent: Any) -> str:
    if not isinstance(agent, str) or not AGENT_NAME.fullmatch(agent):
        raise AgentMemoryError("AGENT_MEMORY_AGENT_INVALID")
    return agent


def _connect(agent: str) -> sqlite3.Connection:
    path = _root() / f"{agent}.sqlite3"
    connection = sqlite3.connect(path, timeout=30)
    connection.row_factory = sqlite3.Row
    connection.execute("PRAGMA journal_mode=WAL")
    connection.execute("PRAGMA busy_timeout=30000")
    connection.executescript(
        """
        CREATE TABLE IF NOT EXISTS experiences (
            id TEXT PRIMARY KEY,
            agent TEXT NOT NULL,
            action TEXT NOT NULL,
            phase TEXT,
            script TEXT,
            sha256 TEXT,
            outcome TEXT NOT NULL,
            exit_code INTEGER,
            error_code TEXT,
            signature TEXT,
            repair_script TEXT,
            attempt INTEGER NOT NULL DEFAULT 1,
            duration_seconds REAL,
            detail TEXT,
            created_at TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS experiences_signature
            ON experiences(agent, signature, created_at DESC);
        CREATE INDEX IF NOT EXISTS experiences_script
            ON experiences(agent, script, created_at DESC);
        CREATE TABLE IF NOT EXISTS fixes (
            signature TEXT NOT NULL,
            repair_script TEXT NOT NULL,
            successes INTEGER NOT NULL DEFAULT 0,
            failures INTEGER NOT NULL DEFAULT 0,
            last_success_at TEXT,
            updated_at TEXT NOT NULL,
            PRIMARY KEY (signature, repair_script)
        );
        """
    )
    return connection


def _now() -> str:
    return datetime.now(UTC).isoformat()


def _clip(value: Any) -> str | None:
    if value is None:
        return None
    text = str(value)
    return text[:MAX_TEXT]


def failure_signature(
    error_code: Any,
    stderr: Any,
    exit_code: Any = None,
    script: Any = None,
) -> str | None:
    """Stable key for one failure shape, resilient to timestamps and addresses."""
    pieces = [
        str(error_code or ""),
        str(script or ""),
        str(exit_code if exit_code is not None else ""),
    ]
    text = str(stderr or "").strip()
    if text:
        meaningful = [line.strip() for line in text.splitlines() if line.strip()]
        sample = "\n".join(meaningful[-8:]) if meaningful else ""
        sample = TIMESTAMP.sub("<ts>", sample)
        sample = UUID_TEXT.sub("<uuid>", sample)
        sample = ADDRESS.sub("<addr>", sample)
        sample = PID_TEXT.sub("pid <n>", sample)
        pieces.append(sample.lower())
    payload = "\n".join(pieces).strip()
    if not payload:
        return None
    return hashlib.sha256(payload.encode("utf-8", "replace")).hexdigest()[:32]


def remember_experience(
    agent: str,
    *,
    action: str,
    outcome: str,
    phase: str | None = None,
    script: str | None = None,
    sha256: str | None = None,
    exit_code: int | None = None,
    error_code: str | None = None,
    signature: str | None = None,
    repair_script: str | None = None,
    attempt: int = 1,
    duration_seconds: float | None = None,
    detail: str | None = None,
) -> dict[str, Any]:
    agent = _validate_agent(agent)
    if outcome not in ("succeeded", "failed", "skipped"):
        raise AgentMemoryError("AGENT_MEMORY_OUTCOME_INVALID")
    experience_id = f"exp_{uuid.uuid4().hex[:20]}"
    created_at = _now()
    with _connect(agent) as connection:
        connection.execute(
            """
            INSERT INTO experiences (
                id, agent, action, phase, script, sha256, outcome, exit_code,
                error_code, signature, repair_script, attempt, duration_seconds,
                detail, created_at
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            """,
            (
                experience_id,
                agent,
                action[:64],
                _clip(phase),
                _clip(script),
                _clip(sha256),
                outcome,
                exit_code,
                _clip(error_code),
                signature,
                _clip(repair_script),
                max(1, int(attempt)),
                duration_seconds,
                _clip(detail),
                created_at,
            ),
        )
        total = connection.execute(
            "SELECT COUNT(*) FROM experiences WHERE agent = ?", (agent,)
        ).fetchone()[0]
        if total > MAX_EXPERIENCES:
            connection.execute(
                """
                DELETE FROM experiences WHERE id IN (
                    SELECT id FROM experiences WHERE agent = ?
                    ORDER BY created_at ASC LIMIT ?
                )
                """,
                (agent, total - MAX_EXPERIENCES),
            )
    return {"id": experience_id, "created_at": created_at, "signature": signature}


def learn_fix(agent: str, signature: str, repair_script: str, succeeded: bool) -> None:
    agent = _validate_agent(agent)
    if not signature or not repair_script:
        raise AgentMemoryError("AGENT_MEMORY_FIX_INVALID")
    now = _now()
    with _connect(agent) as connection:
        row = connection.execute(
            (
                "SELECT successes, failures, last_success_at FROM fixes "
                "WHERE signature = ? AND repair_script = ?"
            ),
            (signature, repair_script),
        ).fetchone()
        successes = int(row["successes"]) if row else 0
        failures = int(row["failures"]) if row else 0
        if succeeded:
            successes += 1
            last_success = now
        else:
            failures += 1
            last_success = row["last_success_at"] if row else None
        connection.execute(
            """
            INSERT INTO fixes (
                signature, repair_script, successes, failures, last_success_at, updated_at
            )
            VALUES (?, ?, ?, ?, ?, ?)
            ON CONFLICT(signature, repair_script) DO UPDATE SET
                successes = excluded.successes,
                failures = excluded.failures,
                last_success_at = excluded.last_success_at,
                updated_at = excluded.updated_at
            """,
            (signature, repair_script, successes, failures, last_success, now),
        )
        total = connection.execute("SELECT COUNT(*) FROM fixes").fetchone()[0]
        if total > MAX_FIXES:
            connection.execute(
                """
                DELETE FROM fixes WHERE (signature, repair_script) IN (
                    SELECT signature, repair_script FROM fixes
                    ORDER BY last_success_at IS NULL, last_success_at ASC LIMIT ?
                )
                """,
                (total - MAX_FIXES,),
            )


def suggest_fixes(agent: str, signature: str | None, limit: int = 5) -> list[dict[str, Any]]:
    agent = _validate_agent(agent)
    if not signature:
        return []
    limit = max(1, min(int(limit), 20))
    with _connect(agent) as connection:
        rows = connection.execute(
            """
            SELECT signature, repair_script, successes, failures, last_success_at
            FROM fixes WHERE signature = ?
            ORDER BY successes DESC, failures ASC, last_success_at DESC LIMIT ?
            """,
            (signature, limit),
        ).fetchall()
    return [
        {
            "repair_script": row["repair_script"],
            "successes": row["successes"],
            "failures": row["failures"],
            "last_success_at": row["last_success_at"],
            "trusted": row["successes"] > 0 and row["successes"] > row["failures"],
        }
        for row in rows
    ]


def rank_repairs(
    agent: str,
    signature: str | None,
    scripts: list[str],
    *,
    quarantine_after: int = 3,
) -> dict[str, Any]:
    """Order declared repairs by learned effectiveness and quarantine dead ones.

    A repair that has failed at least ``quarantine_after`` times without ever
    succeeding is skipped instead of burning the remaining repair budget. The
    caller still reports it, so the operator can see why nothing ran.
    """

    agent = _validate_agent(agent)
    ordered = list(scripts)
    quarantined: list[str] = []
    if not signature or not scripts:
        return {"ordered": ordered, "quarantined": quarantined}
    known = {
        item["repair_script"]: item for item in suggest_fixes(agent, signature, limit=50)
    }
    for script in scripts:
        item = known.get(script)
        if item and item["successes"] == 0 and item["failures"] >= quarantine_after:
            quarantined.append(script)
    ordered = [script for script in ordered if script not in quarantined]
    # Keep the manifest order as the stable tie-breaker while pulling proven
    # repairs forward.
    index = {script: position for position, script in enumerate(scripts)}
    ordered.sort(
        key=lambda script: (
            -known.get(script, {}).get("successes", 0),
            known.get(script, {}).get("failures", 0),
            index.get(script, 0),
        )
    )
    return {"ordered": ordered, "quarantined": quarantined}


def recall(
    agent: str,
    *,
    script: str | None = None,
    phase: str | None = None,
    outcome: str | None = None,
    signature: str | None = None,
    limit: int = 20,
) -> list[dict[str, Any]]:
    agent = _validate_agent(agent)
    limit = max(1, min(int(limit), 100))
    clauses = ["agent = ?"]
    values: list[Any] = [agent]
    filters = (
        ("script", script),
        ("phase", phase),
        ("outcome", outcome),
        ("signature", signature),
    )
    for column, value in filters:
        if value:
            clauses.append(f"{column} = ?")
            values.append(value)
    query = (
        "SELECT id, action, phase, script, sha256, outcome, exit_code, error_code,"
        " signature, repair_script, attempt, duration_seconds, created_at"
        f" FROM experiences WHERE {' AND '.join(clauses)} ORDER BY created_at DESC LIMIT ?"
    )
    values.append(limit)
    with _connect(agent) as connection:
        rows = connection.execute(query, values).fetchall()
    return [dict(row) for row in rows]


def stats(agent: str) -> dict[str, Any]:
    agent = _validate_agent(agent)
    with _connect(agent) as connection:
        total = connection.execute(
            "SELECT COUNT(*) FROM experiences WHERE agent = ?", (agent,)
        ).fetchone()[0]
        successes = connection.execute(
            "SELECT COUNT(*) FROM experiences WHERE agent = ? AND outcome = 'succeeded'", (agent,)
        ).fetchone()[0]
        failed = connection.execute(
            "SELECT COUNT(*) FROM experiences WHERE agent = ? AND outcome = 'failed'",
            (agent,),
        ).fetchone()[0]
        fixes = connection.execute("SELECT COUNT(*) FROM fixes").fetchone()[0]
        top = connection.execute(
            """
            SELECT signature, COUNT(*) AS failures FROM experiences
            WHERE agent = ? AND outcome = 'failed' AND signature IS NOT NULL
            GROUP BY signature ORDER BY failures DESC LIMIT 5
            """,
            (agent,),
        ).fetchall()
    return {
        "experiences": total,
        "succeeded": successes,
        "failed": failed,
        "success_rate": round(successes / total, 4) if total else None,
        "learned_fixes": fixes,
        "top_failures": [dict(row) for row in top],
    }


def forget_experience(agent: str, experience_id: str) -> bool:
    agent = _validate_agent(agent)
    if not isinstance(experience_id, str) or not experience_id.startswith("exp_"):
        raise AgentMemoryError("AGENT_MEMORY_ID_INVALID")
    with _connect(agent) as connection:
        cursor = connection.execute(
            "DELETE FROM experiences WHERE agent = ? AND id = ?", (agent, experience_id)
        )
    return cursor.rowcount > 0


def prune_memory(agent: str, keep_experiences: int = 500, keep_fixes: int = 200) -> dict[str, int]:
    """Bound memory growth while keeping every successful lesson.

    Successes sort ahead of failures, so a prune never discards the evidence
    that made a repair trusted; only the oldest surplus rows are dropped.
    """
    agent = _validate_agent(agent)
    if not isinstance(keep_experiences, int) or not 1 <= keep_experiences <= 5000:
        raise AgentMemoryError("AGENT_MEMORY_KEEP_INVALID")
    if not isinstance(keep_fixes, int) or not 1 <= keep_fixes <= 2000:
        raise AgentMemoryError("AGENT_MEMORY_KEEP_INVALID")
    with _connect(agent) as connection:
        before = connection.execute(
            "SELECT COUNT(*) FROM experiences WHERE agent = ?", (agent,)
        ).fetchone()[0]
        connection.execute(
            """
            DELETE FROM experiences
            WHERE agent = ? AND id NOT IN (
                SELECT id FROM experiences WHERE agent = ?
                ORDER BY CASE WHEN outcome = 'succeeded' THEN 0 ELSE 1 END,
                         created_at DESC, id DESC
                LIMIT ?
            )
            """,
            (agent, agent, keep_experiences),
        )
        deleted_experiences = before - connection.execute(
            "SELECT COUNT(*) FROM experiences WHERE agent = ?", (agent,)
        ).fetchone()[0]
        fixes_before = connection.execute("SELECT COUNT(*) FROM fixes").fetchone()[0]
        connection.execute(
            """
            DELETE FROM fixes
            WHERE rowid NOT IN (
                SELECT rowid FROM fixes
                ORDER BY successes DESC, last_success_at DESC, updated_at DESC
                LIMIT ?
            )
            """,
            (keep_fixes,),
        )
        remaining_fixes = connection.execute("SELECT COUNT(*) FROM fixes").fetchone()[0]
        deleted_fixes = fixes_before - remaining_fixes
    return {
        "deleted_experiences": deleted_experiences,
        "deleted_fixes": deleted_fixes,
        "kept_experiences": min(before, keep_experiences),
        "kept_fixes": min(fixes_before, keep_fixes),
    }


def diagnose(agent: str, payload: dict[str, Any]) -> dict[str, Any]:
    """Explain the current or last failure and what worked before."""
    agent = _validate_agent(agent)
    script = payload.get("script") if isinstance(payload.get("script"), str) else None
    signature = payload.get("signature") if isinstance(payload.get("signature"), str) else None
    if not signature and (payload.get("stderr") or payload.get("error_code")):
        signature = failure_signature(
            payload.get("error_code"),
            payload.get("stderr"),
            payload.get("exit_code"),
            script,
        )
    recent = recall(
        agent,
        script=script,
        outcome="failed",
        signature=signature,
        limit=int(payload.get("limit", 10) or 10),
    )
    if not signature and recent:
        signature = recent[0]["signature"]
    suggestions = suggest_fixes(agent, signature)
    return {
        "status": "succeeded",
        "signature": signature,
        "script": script,
        "recent_failures": recent,
        "suggested_repairs": suggestions,
        "trusted_repair": suggestions[0] if suggestions and suggestions[0]["trusted"] else None,
        "side_effects": False,
    }


LESSONS_VERSION = 1
MAX_LESSONS = 2_000
SIGNATURE_TEXT = re.compile(r"^[0-9a-f]{16,64}$")


def export_lessons(agent: str) -> dict[str, Any]:
    """Export learned repair mappings only: no host details, prompts or output."""
    agent = _validate_agent(agent)
    with _connect(agent) as connection:
        rows = connection.execute(
            """
            SELECT signature, repair_script, successes, failures, last_success_at
            FROM fixes ORDER BY signature, repair_script LIMIT ?
            """,
            (MAX_LESSONS,),
        ).fetchall()
    return {
        "version": LESSONS_VERSION,
        "source_agent": agent,
        "exported_at": _now(),
        "fixes": [dict(row) for row in rows],
        "count": len(rows),
        "contains_secrets": False,
    }


def _lesson_script(value: Any) -> str | None:
    if not isinstance(value, str) or not value.endswith(".sh") or len(value) > 300:
        return None
    if value.startswith("/") or ".." in Path(value).parts or any(ch.isspace() for ch in value):
        return None
    return value


def import_lessons(agent: str, payload: Any) -> dict[str, Any]:
    """Merge another node's learned fixes into this Agent's memory."""
    agent = _validate_agent(agent)
    if not isinstance(payload, dict) or payload.get("version") != LESSONS_VERSION:
        raise AgentMemoryError("AGENT_MEMORY_LESSONS_INVALID")
    fixes = payload.get("fixes")
    if not isinstance(fixes, list) or len(fixes) > MAX_LESSONS:
        raise AgentMemoryError("AGENT_MEMORY_LESSONS_INVALID")
    imported = 0
    upgraded = 0
    unchanged = 0
    skipped = 0
    with _connect(agent) as connection:
        for item in fixes:
            if not isinstance(item, dict):
                skipped += 1
                continue
            signature = item.get("signature")
            script = _lesson_script(item.get("repair_script"))
            successes = item.get("successes")
            failures = item.get("failures")
            if (
                not isinstance(signature, str)
                or not SIGNATURE_TEXT.fullmatch(signature)
                or script is None
                or not isinstance(successes, int)
                or not isinstance(failures, int)
                or not 0 <= successes <= 1_000_000
                or not 0 <= failures <= 1_000_000
            ):
                skipped += 1
                continue
            existing = connection.execute(
                "SELECT successes, failures, last_success_at FROM fixes "
                "WHERE signature = ? AND repair_script = ?",
                (signature, script),
            ).fetchone()
            now = _now()
            if existing is None:
                connection.execute(
                    """
                    INSERT INTO fixes (
                        signature, repair_script, successes, failures, last_success_at, updated_at
                    ) VALUES (?, ?, ?, ?, NULL, ?)
                    """,
                    (signature, script, successes, failures, now),
                )
                imported += 1
                continue
            merged_successes = max(int(existing["successes"]), successes)
            merged_failures = min(int(existing["failures"]), failures)
            if (
                merged_successes == existing["successes"]
                and merged_failures == existing["failures"]
            ):
                unchanged += 1
                continue
            connection.execute(
                "UPDATE fixes SET successes = ?, failures = ?, updated_at = ? "
                "WHERE signature = ? AND repair_script = ?",
                (merged_successes, merged_failures, now, signature, script),
            )
            upgraded += 1
        total = connection.execute("SELECT COUNT(*) FROM fixes").fetchone()[0]
        if total > MAX_FIXES:
            connection.execute(
                """
                DELETE FROM fixes WHERE (signature, repair_script) IN (
                    SELECT signature, repair_script FROM fixes
                    ORDER BY last_success_at IS NULL, last_success_at ASC LIMIT ?
                )
                """,
                (total - MAX_FIXES,),
            )
    return {
        "status": "succeeded",
        "imported": imported,
        "upgraded": upgraded,
        "unchanged": unchanged,
        "skipped": skipped,
        "side_effects": bool(imported or upgraded),
    }
