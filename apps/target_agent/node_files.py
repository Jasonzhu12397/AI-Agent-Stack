"""Target Agent facade for the shared node-files runner."""

from packages.node_files_runner import (  # noqa: F401
    DEFAULT_BUNDLE_ROOTS,
    IMAGE_ROOT_ENV,
    PHASES,
    ROOTS_ENV,
    STATE_ENV,
    NodeFilesError,
    discover_stages,
    inspect_bundle,
    preflight,
)
from packages.node_files_runner import (
    execute as _execute,
)


def execute(payload: dict[str, object]) -> dict[str, object]:
    """Run as the target Agent so its experience memory is host-specific."""
    return _execute(payload, agent="target")
