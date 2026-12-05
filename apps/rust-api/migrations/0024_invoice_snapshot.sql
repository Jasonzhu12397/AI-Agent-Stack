-- 0024_invoice_snapshot
--
-- Freeze the buyer identity onto the order so a later billing profile edit
-- cannot rewrite an already issued invoice.
ALTER TABLE "core_order" ADD COLUMN "invoice_legal_name" varchar(160) NOT NULL DEFAULT '';
ALTER TABLE "core_order" ADD COLUMN "invoice_tax_id" varchar(64) NOT NULL DEFAULT '';
ALTER TABLE "core_order" ADD COLUMN "invoice_country" varchar(2) NOT NULL DEFAULT '';
