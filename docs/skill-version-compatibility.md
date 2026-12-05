# Skill version compatibility

Skills are project-scoped and versioned. Behavior that changed in this pass:

## Immutable versions

`agent_control_skills` is keyed by `(project_id, name, version)`. Creating the
same name and version twice returns `SKILL_VERSION_CONFLICT`; an existing row is
never overwritten.

```http
POST /api/v1/control/projects/<project>/skills/<skill>/enable
POST /api/v1/control/projects/<project>/skills/<skill>/disable
DELETE /api/v1/control/projects/<project>/skills/<skill>
```

Disabling and deleting are refused with `SKILL_DEPENDENCY_IN_USE` while an
enabled skill's `requires` matches that version. Re-enabling re-resolves
dependencies against currently enabled skills and fails with
`SKILL_DEPENDENCY_UNSATISFIED` if one was disabled in the meantime. Publishing a lower **major** than a version that already
exists for the same name returns `SKILL_VERSION_REGRESSION`, so consumers
cannot silently fall back to an older contract.

## Strict semver

The version must be `MAJOR.MINOR.PATCH` with numeric components. Existing
free-form tags are no longer accepted for new skills, because compatibility
math requires a parseable triple.

## Manifest fields

```json
{
  "entrypoint": "skills/report.py",
  "actions": ["report.build"],
  "compat": {"platform_api": 2},
  "requires": [
    {"name": "base-skill", "version": "^1.4.0"},
    {"name": "renderer", "version": "~2.1.0"}
  ]
}
```

- `compat.platform_api` must be in the supported set (currently 1, 2, 3);
  anything else fails with `SKILL_PLATFORM_API_UNSUPPORTED` before insert.
- `requires` is limited to 16 entries. Each entry accepts only `name` and
  `version`. Constraints support:
  - `1.2.3` exact
  - `^1.2.3` same major, at least the given version
  - `~1.2.3` same major and minor, at least the given patch
  - `>=1.2.3`
  - `1.*` / `1.2.*`
- A dependency must already exist (enabled or disabled) at creation time;
  otherwise the request fails with `SKILL_DEPENDENCY_UNSATISFIED`. Resolution
  is deliberately not deferred to execution.

## Role authorization

`allowed_roles` is a non-empty subset of `["eph", "target"]` and defaults to
both. Both lease paths filter the skill catalog with JSONB containment:

```sql
AND allowed_roles @> %s::jsonb   -- e.g. ["target"]
```

A target agent therefore never receives a skill published for `eph` only, and
vice versa. This is role isolation inside a project; per-user ACLs and cross-
project sharing are not implemented.


## Rollback

`POST /api/v1/control/projects/<project>/skills/<skill>/rollback` re-enables an
already installed version and disables every other version of the same name.
The target's own dependencies must be enabled and every enabled dependent must
still match the target version; otherwise the request fails with
`SKILL_DEPENDENCY_UNSATISFIED` or `SKILL_ROLLBACK_UNSATISFIED` and nothing is
changed. Rollback never reinstalls code and never copies manifests between
projects.


## One enabled version per name

The catalog has no per-consumer version selector, so publishing a new version
replaces the previously enabled version of the same name. Before the swap the
control agent verifies every enabled dependent still matches the new version;
otherwise the publish fails with `SKILL_UPGRADE_UNSATISFIED` and the old version
stays enabled. `rollback` reverses the swap to a previously installed version.
