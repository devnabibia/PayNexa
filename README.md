# PayNexa

**Financial infrastructure for African businesses and fintechs.**

PayNexa is an API-first payment orchestration and reconciliation platform. It is designed to give businesses one integration surface for multiple payment providers, normalized transaction states, reliable webhooks, and settlement visibility.

> Current status: early prototype. The included M-Pesa, Airtel Money, and card adapters are deterministic sandboxes, not live payment integrations. Do not use this service to move real money or store production financial data.

## Current prototype

- Multi-tenant organization creation and bearer API keys
- Provider selection and sandbox failover
- Payment and invoice endpoints
- Idempotency-key support with request-payload mismatch detection in the in-memory domain model
- Exact-origin CORS allowlisting through `CORS_ALLOWED_ORIGINS` (disabled by default)
- Basic invoice reconciliation
- HMAC-SHA256 event signatures
- Authenticated tenant-scoped webhook endpoint registration and listing
- AES-256-GCM encryption for endpoint signing secrets (requires `WEBHOOK_ENCRYPTION_KEY`)
- Initial HTTPS destination checks rejecting local/private literal addresses
- PostgreSQL outbox fan-out for payment events
- Standalone webhook worker with signed delivery, DNS resolution/IP pinning, redirect blocking, timeouts, and exponential retries
- Optional PostgreSQL persistence

## Run locally

```bash
cargo run
```

The API listens on port `8080` by default. Without `DATABASE_URL`, the prototype uses in-memory storage and loses data on restart. Browser origins are blocked by default; set `CORS_ALLOWED_ORIGINS` to a comma-separated list of exact origins such as `http://localhost:5173` for local dashboard development.

With PostgreSQL:

```powershell
$env:DATABASE_URL="postgres://user:password@localhost:5432/paynexa"
cargo run
```

## API overview

All endpoints except `/health` and `POST /v1/organizations` require `Authorization: Bearer <api_key>`.

| Method | Endpoint | Purpose |
|---|---|---|
| GET | `/health` | Health check |
| POST | `/v1/organizations` | Create an organization and issue credentials |
| GET | `/v1/providers` | List available sandbox providers |
| POST | `/v1/providers/:id/health` | Set sandbox provider availability |
| POST / GET | `/v1/invoices` | Create and list invoices |
| POST / GET | `/v1/payments` | Create and list payments |
| GET | `/v1/payments/:id` | Retrieve a payment |
| GET | `/v1/reconciliation` | View reconciliation summary |
| POST | `/v1/reconciliation/run` | Retry eligible unmatched reconciliation |
| GET | `/v1/events` | List signed events |
| POST / GET | `/v1/webhooks` | Register and list tenant-scoped webhook endpoints |
| PATCH / DELETE | `/v1/webhooks/:id` | Enable, disable, or delete a webhook endpoint |

## Roadmap

1. Replace generic JSON-record persistence with typed relational tables and database-enforced tenant isolation.
2. Make payment creation and idempotency atomic under concurrent requests.
3. Complete durable webhook delivery, DNS-pinned SSRF protection, retries, signing verification examples, and delivery logs. Endpoint registration and encrypted secret storage are implemented; payment-event fan-out and a standalone HTTP delivery worker are implemented; deployment wiring, endpoint ownership verification, and receiver-side replay protection remain.
4. Add provider adapter interfaces with explicit sandbox/live modes and secure credential storage.
5. Add settlement imports, reconciliation rules, exception workflows, and audit trails.
6. Add a developer dashboard, organization management, API-key rotation, and usage analytics.
7. Add regulated-provider integrations only through approved commercial and compliance arrangements.

## Development

```bash
cargo test
cargo fmt --check
cargo clippy --all-targets --all-features -- -D warnings
```

## Deployment

A Render Blueprint and Dockerfile are included. Configure secrets in the hosting dashboard; never commit `.env` files, provider credentials, API keys, or webhook secrets.

Built by **Nabibia Systems**.


## Financial data model

Migration `0002_typed_financial_schema.sql` introduces the next-stage relational model while retaining the legacy `records` table for compatibility with the current prototype. It defines tenant-owned organizations and API keys, invoices, payments, provider attempts, idempotency records, webhook event state, tenant-scoped webhook endpoints and delivery outbox, provider accounts, an append-only ledger journal, and audit logs.

All monetary values are stored as integer minor units (for example, cents) rather than floating-point numbers. Tenant-owned records carry an organization identifier, and key business references are unique within an organization. Provider credentials are represented as ciphertext bytes; the application must encrypt them with a managed key before live provider credentials are stored.

**Migration status:** typed persistence is active for organisation/API-key creation, invoice creation, payment records, provider attempts, invoice balance updates, tenant-scoped idempotency responses, and balanced ledger postings. On startup, the service now rebuilds its in-memory read model from the typed organisation, key, invoice, payment, attempt, and idempotency tables, while still loading compatibility-only state from the legacy JSONB `records` table. The payment transaction groups invoice reconciliation, payment attempts, ledger entries, and idempotency response completion in PostgreSQL. The in-memory orchestration and compatibility writes are not yet part of that same transaction, so this is not yet a fully atomic production payment engine. Webhook delivery is still not implemented. Migration `0005_webhook_outbox.sql` adds tenant-scoped HTTPS endpoint records and deduplicated per-endpoint delivery jobs, but endpoint registration/list APIs and AES-256-GCM secret encryption are implemented. URL checks reject non-HTTPS destinations, credential-bearing URLs, local hostnames, and private literal IP addresses; DNS resolution/pinning, redirect-safe delivery, event fan-out, endpoint verification and replay protection remain outstanding. PostgreSQL integration tests verify balanced journals and reject updates/deletions of committed ledger headers and entries; full restart, failure-injection, and concurrent-payment tests remain required.

## Security and production-readiness gates

Before any live-money integration:
- Replace prototype organization creation with an authenticated onboarding and approval process.
- Hash API keys at rest, support scoped keys, rotation, revocation, and last-used tracking.
- Enforce tenant ownership in every query; add PostgreSQL row-level security as defence in depth.
- Complete database-transactional payment processing across provider execution, in-memory state, and compatibility writes. The typed PostgreSQL transaction now includes invoice reconciliation, provider attempts, balanced ledger postings, and idempotency response completion, but abandoned reservations, failure recovery, and concurrent payment behavior still need dedicated integration tests.
- Never mark a payment successful based only on a client request. Confirm provider status using authenticated callbacks or provider-side status queries.
- Encrypt provider secrets using a managed KMS or equivalent; never log credentials or sensitive payment data.
- Add webhook destination verification, SSRF protections, bounded retries with backoff, delivery timeouts, and replay protection.
- Add audit trails, rate limits, request limits, monitoring, backups, restore tests, and incident procedures.
- Complete provider, legal, security, and regulatory reviews for each operating market.

The ledger schema enforces balanced double-entry postings at transaction commit through deferred PostgreSQL constraint triggers. Every ledger transaction must contain entries, and debit totals must equal credit totals separately for each currency. Ledger entries cannot be moved between journal transactions. Migration `0004_immutable_ledger.sql` also rejects updates and deletions of committed journal headers and entries; corrections must use compensating journal transactions.


## Dashboard

A React + TypeScript operations dashboard lives in `dashboard/`. It provides sandbox organisation onboarding, payment and invoice views, provider health, reconciliation, and API-key display.

```bash
cd dashboard
cp .env.example .env
npm install
npm run dev
```

The dashboard defaults to `http://localhost:8080` for the API. Set `VITE_API_URL` to override it. See [the integration quickstart](docs/quickstart.md) and [OpenAPI contract](docs/openapi.yaml).

The dashboard is an early sandbox console. Webhook endpoint management and the delivery worker are implemented in code; the worker must be run as a separate process. Production-grade key management and real payment-provider connections are not yet implemented.


### PostgreSQL integration checks

The Rust CI job runs against PostgreSQL 16. The integration test in
`tests/postgres_ledger.rs` applies the real migrations and verifies that the
database rejects empty journals and unbalanced debit/credit totals, accepts
balanced entries across multiple currencies, and prevents updates or deletions
of committed ledger records. Corrections must be represented by compensating
journals. These checks do not replace end-to-end payment, restart-recovery, or
concurrency testing.
