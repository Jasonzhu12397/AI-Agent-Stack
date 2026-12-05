# Subscription plan changes

`POST /api/v1/tenants/<tenant_id>/billing/subscription/change/` with
`{"plan_code": "<code>"}` changes the latest subscription.

## Upgrade

A target plan priced above the current plan is applied immediately, but only
with a `paid` order that belongs to this tenant and targets that exact plan:

```json
{"plan_code": "pro", "order_id": "<paid-order>"}
```

Missing or unpaid order → `SUBSCRIPTION_UPGRADE_ORDER_REQUIRED`. On success the
subscription plan and status become the target and `active`; budget limits are
raised to at least the target quotas without erasing already purchased grants.

## Downgrade

A target plan priced at or below the current plan is scheduled at the current
period end, not applied immediately. The response contains
`subscription.pending_change` with the target plan and effective time. A later
`scheduled` change replaces the previous one; cancelling the subscription also
marks it `cancelled`.

At settlement a scheduled change whose `effective_at` is due is applied instead
of expiring the subscription: the target plan becomes active, the next period
runs for 30 days (monthly) or 365 days (yearly), and budget limits move to the
target plan. The change row becomes `applied`.

All transitions append billing audit events. Equal target plan is rejected with
`SUBSCRIPTION_PLAN_UNCHANGED`.
