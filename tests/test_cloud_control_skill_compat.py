import pytest

from apps.cloud_control_agent.workspace import (
    WorkspaceError,
    normalize_plugin,
    normalize_skill,
    version_matches,
)


def _manifest(**overrides):
    base = {"entrypoint": "skills/report.py", "actions": ["report.build"]}
    base.update(overrides)
    return base


def test_version_matching_supports_caret_tilde_floor_and_wildcards():
    assert version_matches("1.4.2", "^1.2.0")
    assert not version_matches("2.0.0", "^1.2.0")
    assert version_matches("1.2.5", "~1.2.3")
    assert not version_matches("1.3.0", "~1.2.3")
    assert version_matches("2.1.0", ">=1.5.0")
    assert not version_matches("1.4.9", ">=1.5.0")
    assert version_matches("1.6.0", "1.*")
    assert version_matches("1.2.9", "1.2.*")
    assert not version_matches("1.3.0", "1.2.*")
    assert version_matches("1.2.3", "1.2.3")


def test_skill_requires_strict_semver_version():
    with pytest.raises(WorkspaceError):
        normalize_skill(
            name="report",
            version="latest",
            manifest=_manifest(),
        )
    with pytest.raises(WorkspaceError):
        normalize_skill(
            name="report",
            version="1.2",
            manifest=_manifest(),
        )
    document = normalize_skill(
        name="report",
        version="1.2.3",
        manifest=_manifest(),
    )
    assert document["version"] == "1.2.3"


def test_skill_rejects_unknown_platform_api():
    with pytest.raises(WorkspaceError) as error:
        normalize_skill(
            name="report",
            version="1.2.3",
            manifest=_manifest(compat={"platform_api": 9}),
        )
    assert "SKILL_PLATFORM_API_UNSUPPORTED" in str(error.value)


def test_skill_dependency_round_trips_and_rejects_bad_constraints():
    document = normalize_skill(
        name="report",
        version="1.2.3",
        manifest=_manifest(requires=[{"name": "base", "version": "^1.0.0"}]),
    )
    assert document["requirements"] == [{"name": "base", "version": "^1.0.0"}]
    with pytest.raises(WorkspaceError):
        normalize_skill(
            name="report",
            version="1.2.3",
            manifest=_manifest(requires=[{"name": "base", "version": "newest"}]),
        )
    with pytest.raises(WorkspaceError):
        normalize_skill(
            name="report",
            version="1.2.3",
            manifest=_manifest(
                requires=[{"name": "base", "version": "^1.0.0", "extra": True}]
            ),
        )


def test_skill_roles_default_to_all_and_reject_unknown_roles():
    document = normalize_skill(
        name="report",
        version="1.2.3",
        manifest=_manifest(),
    )
    assert document["allowed_roles"] == ["eph", "target"]
    document = normalize_skill(
        name="report",
        version="1.2.3",
        manifest=_manifest(),
        allowed_roles=["target"],
    )
    assert document["allowed_roles"] == ["target"]
    with pytest.raises(WorkspaceError):
        normalize_skill(
            name="report",
            version="1.2.3",
            manifest=_manifest(),
            allowed_roles=["admin"],
        )
    with pytest.raises(WorkspaceError):
        normalize_skill(
            name="report",
            version="1.2.3",
            manifest=_manifest(),
            allowed_roles=[],
        )


def test_rollback_reports_constraints_the_target_would_break():
    from apps.cloud_control_agent.workspace import rollback_blocking_requirements

    assert rollback_blocking_requirements("1.2.3", [{"version": "^1.0.0"}]) == []
    assert rollback_blocking_requirements("2.0.0", [{"version": "^1.0.0"}]) == ["^1.0.0"]
    assert rollback_blocking_requirements(
        "1.2.3", [{"version": "1.*"}, {"version": ">=1.5.0"}]
    ) == [
        ">=1.5.0"
    ]



def test_plugin_requires_strict_semver_version():
    plugin = normalize_plugin(
        name="github",
        version="1.2.3",
        kind="connector",
    )
    assert plugin["version"] == "1.2.3"
    with pytest.raises(WorkspaceError):
        normalize_plugin(
            name="github",
            version="latest",
            kind="connector",
        )
