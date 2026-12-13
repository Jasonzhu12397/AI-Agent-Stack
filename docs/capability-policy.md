# Capability policy

Tenant capability policy is a deny-first rule layer evaluated before a
connector capability executes. It sits in front of the existing installation
grant, argument validation and high-risk approval flow, so an approval cannot
bypass a policy denial.

## Model

`platform_capability_policy` stores one row per tenant with `default_effect`
(`allow` or `deny`). `platform_capability_policy_rule` stores rules with three
optional scopes:

- `project_id`: a project in the same tenant, or null for any project.
- `plugin_id`: a connector definition id, or null for any connector.
- `capability`: an exact capability name up to 64 characters, or null for any
  capability of the matched connector.

Every rule has `effect` `allow` or `deny`. Omitted scopes widen the rule.

## Evaluation

1. An explicit deny rule that matches the call blocks it. Deny always wins, even
   if a more specific allow rule also matches.
2. With `default_effect = allow`, a call with no matching deny rule proceeds.
3. With `default_effect = deny`, at least one matching allow rule is required.

Evaluation happens after the installation and capability grant have been
resolved but before argument schema validation and high-risk approval. A denial
returns `CAPABILITY_POLICY_DENIED` with `reason` (`explicit_deny` or
`default_deny`) and the matching `rule_id` when one exists. A policy store
failure fails closed with `CAPABILITY_POLICY_UNAVAILABLE`.

Policy cannot be changed by a service identity, even one holding the `admin`
tenant role; automation must not be able to relax the constraints that govern
it. Human owners and administrators can read and replace the policy.

## API

| Method | Path | Purpose |
| --- | --- | --- |
| `GET` | `/api/v1/tenants/{tenant_id}/capability-policy/` | Read the default effect and rules |
| `PUT` | `/api/v1/tenants/{tenant_id}/capability-policy/` | Replace the default effect and the complete rule set atomically |

`PUT` body:

```json
{
  "default_effect": "deny",
  "rules": [
    {
      "project_id": "project-id",
      "plugin_id": null,
      "capability": "github.create_issue",
      "effect": "allow"
    },
    {
      "plugin_id": "plugin-id",
      "capability": "github.delete_repo",
      "effect": "deny"
    }
  ]
}
```

Limits and validation: at most 200 rules, unique scope/effect combinations,
project ids must belong to the tenant, connector ids must exist, and effect
values must be `allow` or `deny`. The replacement, policy row and audit event
commit in one transaction, so a failed update cannot leave a partial policy.

## Console

The Governance Center exposes the default effect, current rules, scope
selectors for projects and connectors, an exact capability input, and a save
action. Members without tenant administrator permission do not see the panel.
