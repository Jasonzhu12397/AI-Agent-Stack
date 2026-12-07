"""Command handlers shared by EPH and Target for memory and diagnosis."""

from __future__ import annotations

from typing import Any

from packages.agent_memory import (
    AgentMemoryError,
    diagnose,
    export_lessons,
    forget_experience,
    import_lessons,
    prune_memory,
    recall,
    stats,
)


def handle(agent: str, action: str, payload: dict[str, Any]) -> dict[str, Any] | None:
    """Return a response for memory actions, or None when the action is not ours."""
    if action.endswith(".node_files.diagnose"):
        return diagnose(agent, payload)
    if action.endswith(".memory.recall"):
        experiences = recall(
            agent,
            script=payload.get("script"),
            phase=payload.get("phase"),
            outcome=payload.get("outcome"),
            signature=payload.get("signature"),
            limit=int(payload.get("limit", 20) or 20),
        )
        return {
            "status": "succeeded",
            "experiences": experiences,
            "count": len(experiences),
            "side_effects": False,
        }
    if action.endswith(".memory.stats"):
        return {"status": "succeeded", "memory": stats(agent), "side_effects": False}
    if action.endswith(".memory.export"):
        return {"status": "succeeded", "lessons": export_lessons(agent), "side_effects": False}
    if action.endswith(".memory.import"):
        try:
            return import_lessons(agent, payload.get("lessons"))
        except AgentMemoryError as exc:
            return {
                "status": "blocked",
                "error_code": exc.code,
                "output": {"detail": exc.detail},
                "side_effects": False,
            }
    if action.endswith(".memory.prune"):
        try:
            result = prune_memory(
                agent,
                keep_experiences=int(payload.get("keep_experiences", 500) or 500),
                keep_fixes=int(payload.get("keep_fixes", 200) or 200),
            )
        except (AgentMemoryError, TypeError, ValueError) as exc:
            return {
                "status": "blocked",
                "error_code": (
                    exc.code
                    if isinstance(exc, AgentMemoryError)
                    else "AGENT_MEMORY_KEEP_INVALID"
                ),
                "output": {"detail": str(getattr(exc, "detail", exc))},
                "side_effects": False,
            }
        return {
            "status": "succeeded",
            "deleted": result["deleted_experiences"],
            "pruned": result,
            "side_effects": result["deleted_experiences"] > 0 or result["deleted_fixes"] > 0,
        }
    if action.endswith(".memory.forget"):
        experience_id = payload.get("experience_id")
        try:
            deleted = forget_experience(agent, experience_id)
        except AgentMemoryError as exc:
            return {
                "status": "blocked",
                "error_code": exc.code,
                "output": {"detail": exc.detail},
                "side_effects": False,
            }
        return {
            "status": "succeeded",
            "deleted": deleted,
            "experience_id": experience_id,
            "side_effects": deleted,
        }
    return None
