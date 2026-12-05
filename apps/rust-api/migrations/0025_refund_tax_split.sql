-- 0025_refund_tax_split
--
-- A refunded amount includes tax. Track the tax slice separately so tax
-- reporting can net refunds instead of overstating collected tax.
ALTER TABLE "core_order" ADD COLUMN "refunded_subtotal_cents" BIGINT NOT NULL DEFAULT 0;
ALTER TABLE "core_order" ADD COLUMN "refunded_tax_cents" BIGINT NOT NULL DEFAULT 0;
