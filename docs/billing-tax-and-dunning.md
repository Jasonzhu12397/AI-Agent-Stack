# Tax and dunning

Two additions close the invoice and failed-payment paths without pretending the
platform can charge a card on its own.

## Tax

Tenant administrators set a billing profile once:

```http
PUT /api/v1/tenants/<tenant_id>/billing/tax-profile/
{"legal_name":"Acme Cloud Ltd.","tax_id":"91310000MA1FL0000X","country":"CN","tax_rate_bps":600,"tax_label":"VAT 6%"}
```

`tax_rate_bps` is basis points, so 600 means 6%. The range is 0 to 3000 and
`country` must be an ISO 3166-1 alpha-2 code. Rates are integers on purpose:
fractional sales-tax rates round-trip without floating point drift.

Every new order quotes tax on the net plan price:

- `subtotal_cents` is the plan price
- `tax_cents = round_half_up(subtotal_cents * tax_rate_bps / 10000)`
- `amount_cents` is the total actually sent to the payment provider
- `tax_rate_bps` and `tax_label` are frozen onto the order row

Refunds continue to operate on `amount_cents`, so a refund returns tax as well.
Tax rate changes affect only orders created afterwards.

## Invoice record

```http
GET /api/v1/tenants/<tenant_id>/billing/orders/<order_id>/invoice/
```

Only `paid` orders produce an invoice; anything else returns
`INVOICE_ORDER_NOT_PAID` with 409. The buyer identity is frozen onto the order
at creation (`invoice_legal_name`, `invoice_tax_id`, `invoice_country`) so editing
the billing profile later cannot rewrite an issued invoice. The response carries
`invoice_number` (`INV-<order id>`), `issued_at` (the paid timestamp), the buyer
block, and the order's net/tax/rate/total/refund lines. A PDF rendering and a
seller identity block remain PLANNED; this endpoint is the immutable record they
will render from.

## Tax summary

```http
GET /api/v1/tenants/<tenant_id>/billing/tax-summary/?from=2026-01-01&to=2026-03-31
```

The range is optional and inclusive; `from`/`to` must be `YYYY-MM-DD`, and `to`
covers the whole day. Only `paid` orders count. The response groups by currency:

```json
{"totals":[{"currency":"CNY","orders":12,"subtotal_cents":120000,"tax_cents":7200,"total_cents":127200,"refunded_cents":0}]}
```

`refunded_cents` is the cumulative refunded total on those orders, so a refunded
invoice still contributes its original tax while the refund amount is visible
separately. This is a reporting aggregate, not a filed tax return.

## Dunning

`POST /billing/subscription/auto-renew/` with `{"enabled": true}` flips
`renewal_mode` to `auto`. The platform does not hold a reusable payment token,
so automatic renewal cannot silently charge: it fails into a controlled state.

When settlement sees an `auto` subscription whose period has ended:

1. Status becomes `past_due` and an attempt row is written with reason
   `auto_renewal_uncollected`.
2. The grace window `BILLING_GRACE_DAYS` (default 3, clamped to 0-30) keeps the
   subscription and its budget alive.
3. Once the grace window passes, settlement expires the subscription, marks
   non-recovered attempts `failed` and audits `billing.subscription.dunning_exhausted`.

`GET /billing/dunning/` returns the last 50 attempts with attempt number,
status, reason, related order and creation time.

`renew_subscription` still accepts a paid order for the same plan, which
recovers a `past_due` subscription and resets its period.

Provider-side charging with stored tokens, retry ladders and invoice PDFs are
not implemented; they require a real payment integration and are tracked as
PLANNED.


## Refund tax split

A refund of `cents` is split between net and tax by the order's tax rate and
stored in `refunded_subtotal_cents` / `refunded_tax_cents`. The final refund of a
fully refunded order settles the exact remainder, so rounding leaves no
residue. `GET /billing/tax-summary/` includes paid, partially refunded and fully
refunded orders and reports both gross (`tax_cents`) and collected-after-refund
(`net_tax_cents`) totals.


## Printable invoice

`GET /billing/orders/<id>/invoice.html` renders the same frozen buyer and seller
identity as the JSON invoice, with escaped text and a print-friendly table.
`GET /billing/orders/<id>/invoice/` remains the machine-readable form. Only paid
orders have either document.


The JSON invoice also carries `lines` and `totals` (including `net_cents` after
refunds) so a client can print or archive it without recomputing the split.


## Recovery after dunning

When an ordinary order for the same plan as a `past_due` subscription is paid,
the subscription returns to `active`, its period advances from the previous
period end, and its open dunning attempts are marked `recovered`. This closes
the loop without pretending the platform can charge a card it never stored.


## Invoice rendering

Two immutable renderings are available for paid orders: `invoice.html` for
browsers and `invoice.pdf` for archival or email. The PDF is generated in
process from the frozen order snapshot, uses the standard `STSong-Light` CJK
font so no font file has to ship with the platform, and references no external
resources.
