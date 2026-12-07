-- 0023_billing_tax_and_dunning
--
-- Split order totals into a net subtotal and a tax line so invoices remain
-- auditable, keep a per tenant billing profile that carries the tax rate, and
-- record dunning attempts when an automatic renewal cannot collect payment.
ALTER TABLE "core_order" ADD COLUMN "subtotal_cents" BIGINT NOT NULL DEFAULT 0 CHECK ("subtotal_cents" >= 0);
ALTER TABLE "core_order" ADD COLUMN "tax_cents" BIGINT NOT NULL DEFAULT 0 CHECK ("tax_cents" >= 0);
ALTER TABLE "core_order" ADD COLUMN "tax_rate_bps" integer NOT NULL DEFAULT 0 CHECK ("tax_rate_bps" >= 0 AND "tax_rate_bps" <= 3000);
ALTER TABLE "core_order" ADD COLUMN "tax_label" varchar(64) NOT NULL DEFAULT '';

CREATE TABLE "core_billingprofile" (
    "id" TEXT NOT NULL PRIMARY KEY,
    "legal_name" varchar(160) NOT NULL,
    "tax_id" varchar(64) NOT NULL,
    "country" varchar(2) NOT NULL,
    "tax_rate_bps" integer NOT NULL CHECK ("tax_rate_bps" >= 0 AND "tax_rate_bps" <= 3000),
    "tax_label" varchar(64) NOT NULL,
    "created_at" TIMESTAMP NOT NULL,
    "updated_at" TIMESTAMP NOT NULL,
    "tenant_id" TEXT NOT NULL UNIQUE REFERENCES "core_tenant" ("id")
);

CREATE TABLE "core_dunningattempt" (
    "id" TEXT NOT NULL PRIMARY KEY,
    "attempt_no" integer NOT NULL CHECK ("attempt_no" >= 1),
    "status" varchar(16) NOT NULL,
    "reason" varchar(80) NOT NULL,
    "order_id" TEXT NULL REFERENCES "core_order" ("id"),
    "scheduled_at" TIMESTAMP NOT NULL,
    "created_at" TIMESTAMP NOT NULL,
    "updated_at" TIMESTAMP NOT NULL,
    "subscription_id" TEXT NOT NULL REFERENCES "core_subscription" ("id"),
    "tenant_id" TEXT NOT NULL REFERENCES "core_tenant" ("id")
);

CREATE INDEX "core_dunningattempt_subscription_id_1c5a73ee"
    ON "core_dunningattempt" ("subscription_id");
CREATE INDEX "core_dunningattempt_tenant_id_3f6a2f10"
    ON "core_dunningattempt" ("tenant_id");
