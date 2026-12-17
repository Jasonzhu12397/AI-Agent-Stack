"""Compatibility import for the shared Ironic read-only client."""

from packages.agent_contracts.ironic_api import (
    IronicObservationError,
    get_ironic_node,
    ironic_api_configured,
)

__all__ = [
    "IronicObservationError",
    "get_ironic_node",
    "ironic_api_configured",
]
