# Release documentation status

This historical 1.1.0 release note described an earlier Python/Django-based
implementation and is no longer an authoritative description of the product.

The SaaS/API backend is now Rust. Django runtime, Django ORM models,
management commands, and Django identity migration compatibility are not
supported. Do not use the old Python API paths or deployment instructions in
this historical document.

For current behavior and implementation status, consult the Rust API source
under `apps/rust-api`, the web application under `apps/web-studio`, the
infrastructure agents under `apps`, and the current architecture and
deployment documentation.
