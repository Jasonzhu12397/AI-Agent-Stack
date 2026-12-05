-- One scheduled downgrade per subscription. An upgrade is applied immediately
-- after a paid order, so rows only represent a future effective change.
CREATE TABLE "core_subscriptionplanchange" (
  "id" TEXT NOT NULL PRIMARY KEY,
  "subscription_id" TEXT NOT NULL,
  "tenant_id" TEXT NOT NULL,
  "target_plan_id" TEXT NOT NULL,
  "status" varchar(16) NOT NULL,
  "effective_at" TIMESTAMP NOT NULL,
  "created_by_id" integer NULL,
  "created_at" TIMESTAMP NOT NULL,
  "updated_at" TIMESTAMP NOT NULL,
  CONSTRAINT "uniq_subscription_plan_change" UNIQUE ("subscription_id")
);
CREATE INDEX "core_subscriptionplanchange_tenant" ON "core_subscriptionplanchange" ("tenant_id");
