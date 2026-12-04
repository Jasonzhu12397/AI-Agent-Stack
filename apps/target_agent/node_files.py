"""Target Agent facade for the shared node-files runner."""

from packages.node_files_runner import (  # noqa: F401
    DEFAULT_BUNDLE_ROOTS,
    PHASES,
    ROOTS_ENV,
    STATE_ENV,
    NodeFilesError,
    execute,
    inspect_bundle,
)
