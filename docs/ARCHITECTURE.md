# Architecture and delivery plan

## Current foundation

- Rust 2021 service using Axum and Tokio.
- Tenant-scoped bearer API keys; only key hashes are used for lookup.
- Sandbox adapters for M-Pesa, Airtel Money and cards.
- Provider preference and failover routing.
- Payment attempts, invoice matching and reconciliation summaries.
- HMAC-SHA256 signatures on recorded event payloads.
- Optional PostgreSQL persistence through SQLx migrations.

## Target product

PayNexa should become a payment operations layer for merchants, platforms, SACCOs and software providers. The API should provide one integration surface while keeping each provider integration isolated behind an adapter contract.

## Target modules

1. Identity and tenants: organization onboarding, members, roles, API-key scopes, key rotation and audit history.
2. Payment orchestration: payment intents, provider selection, idempotency, status transitions and provider callbacks.
3. Provider integrations: M-Pesa Daraja, Airtel Money and card processor adapters, each with sandbox/live credentials and health checks.
4. Ledger: immutable double-entry postings, reversals and balance snapshots. Payment status must not be treated as a ledger balance.
5. Reconciliation: provider settlement imports, matching rules, exception queues and downloadable reports.
6. Webhooks: durable outbox, signature verification, delivery retries, backoff, replay and endpoint management.
7. Operations console: payment search, provider health, failed transactions, reconciliation exceptions, audit trail and tenant administration.

## Non-negotiable invariants

- Money is represented as integer minor units with an explicit ISO currency.
- Every data access path is tenant-scoped and tested for cross-tenant leakage.
- A payment's state transition and idempotency record are committed atomically.
- Provider callbacks are authenticated, replay-protected and idempotent.
- Ledger entries are append-only; corrections use compensating entries.
- Secrets and cardholder data are never written to logs.
- Sandbox mode is clearly separated from live mode and can never silently fall back to live credentials.

## Current limitations

The current service uses an in-memory domain store with JSONB write-through persistence, not a complete relational ledger. The provider adapters are deterministic simulations. Event records are not yet delivered to customer endpoints. Organization creation is currently public. The service is therefore a development foundation, not a production payment processor.

## Delivery order

1. CI, API contract and security baseline.
2. Relational schema, transaction-safe persistence and idempotency.
3. Tenant membership, API-key lifecycle and onboarding controls.
4. Durable webhook outbox and provider callback verification.
5. Ledger and reconciliation exception workflows.
6. Real provider integrations, sandbox/live isolation and operational console.
7. Security, load, recovery and compliance testing before any live-money pilot.
