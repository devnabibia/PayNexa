# PayNexa

**Financial infrastructure for African businesses and fintechs.**

PayNexa is an API-first payment orchestration and reconciliation platform. It is designed to give businesses one integration surface for multiple payment providers, normalized transaction states, reliable webhooks, and settlement visibility.

> Current status: early prototype. The included M-Pesa, Airtel Money, and card adapters are deterministic sandboxes, not live payment integrations. Do not use this service to move real money or store production financial data.

## Current prototype

- Multi-tenant sandbox organization creation and bearer API keys
- Invite-token gated organisation creation for PostgreSQL-backed deployments
- Provider selection and sandbox failover
- Payment and invoice endpoints
- Tenant-scoped PostgreSQL idempotency reservations (mandatory for database-backed payment requests) with payload mismatch detection, completed-response replay, and an explicit unknown-outcome state that prevents automatic duplicate provider attempts
- Exact-origin CORS allowlisting through `CORS_ALLOWED_ORIGINS` (disabled by default)
- Invoice reconciliation with PostgreSQL-backed payment/invoice reads and transactional late-invoice matching
- Currency-mismatch exceptions surfaced for manual review
- Controlled manual matching for unmatched payments, with currency checks and transactional audit/event records
- Provider settlement batch imports with CSV/JSON entry, duplicate protection, gross/fee/net validation, and line-level payment matching
- HMAC-SHA256 event signatures
- Authenticated tenant-scoped webhook endpoint registration and listing
- AES-256-GCM encryption for endpoint and organisation event-signing secrets (requires stable `WEBHOOK_ENCRYPTION_KEY`)
- Initial HTTPS destination checks rejecting local/private literal addresses
- PostgreSQL outbox fan-out for payment events
- Standalone webhook worker with signed delivery, DNS resolution/IP pinning, redirect blocking, timeouts, and exponential retries
- Reference Go webhook receiver verifies the exact signed body, enforces timestamp freshness, and deduplicates delivery IDs in PostgreSQL
- Dashboard controls to enable, disable, delete endpoints, and rotate signing secrets
- Tenant-scoped API key listing, creation, rotation, and revocation; keys are hashed at rest and can be restricted by permission scope
- Tenant-scoped control-plane audit history for organisation creation, API-key lifecycle, webhook configuration, automatic/manual reconciliation, and settlement imports
- PostgreSQL-backed per-key request throttling (default 120 requests per minute, configurable)
- Optional PostgreSQL persistence

## Run locally

```bash
cargo run
```

The API listens on port `8080` by default. Without `DATABASE_URL`, the prototype uses in-memory storage and loses data on restart. With PostgreSQL, configure both `PAYNEXA_SIGNUP_TOKEN` (at least 32 random characters) and `WEBHOOK_ENCRYPTION_KEY` (64 hexadecimal characters representing 32 random bytes) before starting the API or creating organisations. The encryption key is used for organisation event-signing secrets and webhook endpoint secrets; keep it stable and backed up because losing or changing it makes existing ciphertext unreadable. Browser origins are blocked by default; set `CORS_ALLOWED_ORIGINS` to a comma-separated list of exact origins such as `http://localhost:5173` for local dashboard development.

With PostgreSQL:

```powershell
$env:DATABASE_URL="postgres://user:password@localhost:5432/paynexa"
$keyBytes = New-Object byte[] 32
[System.Security.Cryptography.RandomNumberGenerator]::Fill($keyBytes)
$env:WEBHOOK_ENCRYPTION_KEY = [Convert]::ToHexString($keyBytes).ToLower()
$inviteBytes = New-Object byte[] 32
[System.Security.Cryptography.RandomNumberGenerator]::Fill($inviteBytes)
$env:PAYNEXA_SIGNUP_TOKEN = [Convert]::ToHexString($inviteBytes).ToLower()
cargo run
```

## API overview

All endpoints except `/health` and `POST /v1/organizations` require `Authorization: Bearer <api_key>`.

| Method | Endpoint | Purpose |
|---|---|---|
| GET | `/health` | Health check |
| POST | `/v1/organizations` | Create an organization and issue credentials |
| GET / POST | `/v1/api-keys` | List key metadata and create a key |
| POST | `/v1/api-keys/:id/rotate` | Replace a key and revoke the old one atomically |
| DELETE | `/v1/api-keys/:id` | Revoke an API key |
| GET | `/v1/audit-logs` | View the latest 100 organisation audit events |
| POST / GET | `/v1/settlements` | Import and list provider settlement batches |
| GET | `/v1/settlements/:id` | View settlement batch items and matching outcomes |
| POST | `/v1/settlements/:id/reprocess` | Recheck unresolved items against newly recorded payments |
| POST | `/v1/settlements/:id/items/:item_id/match` | Manually resolve an eligible settlement line with audit reason |
| GET | `/v1/providers` | List available sandbox providers |
| POST | `/v1/providers/:id/health` | Set sandbox provider availability |
| POST / GET | `/v1/invoices` | Create and list invoices |
| POST / GET | `/v1/payments` | Create and list payments |
| GET | `/v1/payments/:id` | Retrieve a payment |
| GET | `/v1/reconciliation` | View reconciliation summary |
| GET | `/v1/idempotency/unknown` | List payment outcomes requiring provider-side review |
| POST | `/v1/reconciliation/run` | Retry eligible unmatched reconciliation |
| GET | `/v1/events` | List signed events |
| POST / GET | `/v1/webhooks` | Register and list tenant-scoped webhook endpoints |
| PATCH / DELETE | `/v1/webhooks/:id` | Enable, disable, or delete a webhook endpoint |
| POST | `/v1/webhooks/:id/rotate-secret` | Rotate the webhook signing secret |
| GET | `/v1/webhooks/:id/deliveries` | View recent delivery attempts |

## Roadmap

1. Replace generic JSON-record persistence with typed relational tables and database-enforced tenant isolation.
2. Make payment creation and idempotency atomic under concurrent requests.
3. Complete webhook production hardening: endpoint ownership verification, production receiver operations and alerting, and a managed worker deployment. Endpoint registration, encrypted secret storage, transactional payment-event fan-out, DNS-pinned SSRF checks, signed delivery, bounded retries, and a Go receiver reference implementation for signature and replay checks are available.
4. Add provider adapter interfaces with explicit sandbox/live modes and secure credential storage.
5. Extend settlement reconciliation with provider-specific file adapters and automated provider statement ingestion; batch import, duplicate protection, late-payment reprocessing, manual exception resolution with financial safeguards, and audit/event fan-out are implemented.
6. Extend the developer dashboard with real user authentication, organisation administration, and usage analytics; scoped API keys are already available.
7. Add regulated-provider integrations only through approved commercial and compliance arrangements.

## Development

```bash
cargo test
cargo fmt --check
cargo clippy --all-targets --all-features -- -D warnings
```

## Deployment

A Render Blueprint and Dockerfile are included. The Blueprint provisions the API, dashboard, and PostgreSQL. Set `PAYNEXA_SIGNUP_TOKEN` (at least 32 random characters) and `WEBHOOK_ENCRYPTION_KEY` in the API service's secret environment before creating organisations or webhook endpoints. Render's `sync: false` prompts apply on initial Blueprint creation; add the signup token manually in the service Environment settings when updating an already-existing service; `PAYNEXA_RATE_LIMIT_PER_MINUTE` defaults to 120. The Blueprint provisions the API and dashboard; the standalone webhook worker is intentionally not provisioned automatically because Render background workers require a paid compute plan. To run it, create a Background Worker from the same repository and branch, use the Dockerfile, set its Docker command to `/usr/local/bin/webhook_worker`, and provide the exact same `DATABASE_URL` and `WEBHOOK_ENCRYPTION_KEY` as the API. Configure secrets in the hosting dashboard; never commit `.env` files, provider credentials, API keys, or webhook secrets.

Built by **Nabibia Systems**.


## Financial data model

Migration `0002_typed_financial_schema.sql` introduces the next-stage relational model while retaining the legacy `records` table for compatibility with the current prototype. It defines tenant-owned organizations and API keys, invoices, payments, provider attempts, idempotency records, webhook event state, tenant-scoped webhook endpoints and delivery outbox, provider accounts, an append-only ledger journal, and audit logs.

All monetary values are stored as integer minor units (for example, cents) rather than floating-point numbers. Tenant-owned records carry an organization identifier, and key business references are unique within an organization. Provider credentials are represented as ciphertext bytes; the application must encrypt them with a managed key before live provider credentials are stored.

**Migration status:** typed persistence is active for organisation/API-key creation, invoice creation, payment records, provider attempts, invoice balance updates, tenant-scoped idempotency responses, and balanced ledger postings. On startup, the service rebuilds its in-memory read model from typed tables while retaining compatibility-only state in the legacy JSONB `records` table. The payment transaction groups invoice reconciliation, payment attempts, ledger entries, webhook event/outbox insertion, and idempotency response completion in PostgreSQL. An idempotency reservation is never automatically reclaimed: stale reservations or persistence failures after provider execution become `unknown` and require provider-side status review before any manual recovery. Database-backed payment/invoice list and payment detail handlers now query typed tables directly, and reconciliation summaries read typed payment records. Late-invoice reconciliation locks eligible payment and invoice rows, updates invoice balances and payment statuses transactionally, and writes signed webhook events/outbox jobs and audit records in the same transaction. Currency mismatches become reviewable exceptions. The in-memory orchestration and compatibility writes are not yet part of the payment-creation transaction, so this is not yet a fully atomic production payment engine. Migration `0005_webhook_outbox.sql` adds tenant-scoped HTTPS endpoints and deduplicated delivery jobs. Migration `0006_api_key_lifecycle.sql` adds safe key display prefixes, `0007_api_key_scopes.sql` adds least-privilege permission scopes, `0008_api_rate_limits.sql` adds shared request-window storage, `0009_idempotency_outcome_state.sql` prevents automatic retries when a provider result may be uncertain, and `0010_idempotency_recovery_metadata.sql` retains limited investigation metadata (reference, amount, currency) without storing the phone number or full request body; legacy keys retain `*` access for compatibility. Endpoint registration, AES-256-GCM secret encryption, signing-secret rotation, payment-event fan-out, DNS resolution/IP pinning, redirect blocking, signed HTTP delivery, bounded retries, delivery history, and dashboard lifecycle controls are implemented. Endpoint ownership verification, provider-side unknown-outcome resolution, and production worker deployment remain outstanding. A Go receiver example demonstrates signed-payload verification, timestamp freshness, and PostgreSQL delivery deduplication; each integrator must deploy and operate its own receiver safely. Migration `0011_organisation_event_secret_ciphertext.sql` moves organisation event-signing secrets into AES-256-GCM encrypted storage and removes migrated plaintext JSONB values. Migration `0012_provider_settlements.sql` adds tenant-scoped settlement batches and line-level matching results; migration `0013_settlement_payment_unique_link.sql` prevents one payment from being allocated to more than one matched settlement line. Migration `0014_idempotency_provider_context.sql` stores the last attempted provider, a successful provider reference when available, and provider attempt count for unknown outcomes without storing phone numbers or full request bodies. PostgreSQL integration tests verify ledger invariants, immutability, tenant-scoped webhook records, API-key scope/revocation, shared rate limits, unknown-outcome idempotency safety, queue row-locking semantics, and settlement matching; full restart, failure-injection, and concurrent-payment tests remain required.

## Security and production-readiness gates

Before any live-money integration:
- Replace the PostgreSQL invite-token signup gate with a real authenticated onboarding and approval process; in-memory local development signup remains open.
- Add scoped API permissions and reliable last-used tracking; API key hashing, tenant-scoped listing, scoped permissions, rotation, revocation, last-used tracking, and PostgreSQL-backed per-key rate limits are implemented in the sandbox.
- Enforce tenant ownership in every query; add PostgreSQL row-level security as defence in depth.
- Complete database-transactional payment processing across provider execution, in-memory state, and compatibility writes. The typed PostgreSQL transaction now includes invoice reconciliation, provider attempts, balanced ledger postings, and idempotency response completion, but a provider-side reconciliation workflow for unknown outcomes and broader failure-injection/concurrent-payment tests still remain.
- Never mark a payment successful based only on a client request. Confirm provider status using authenticated callbacks or provider-side status queries.
- Encrypt provider secrets using a managed KMS or equivalent; never log credentials or sensitive payment data.
- Complete webhook endpoint ownership verification and operational alerting. The Go reference receiver demonstrates HMAC validation, timestamp freshness, and persistent delivery deduplication; worker-side SSRF protection, bounded retries, signing, and delivery timeouts are implemented.
- Expand audit coverage to operational and settlement events; add monitoring, backups, restore tests, and incident procedures. PostgreSQL-backed per-key rate limiting is already implemented.
- Complete provider, legal, security, and regulatory reviews for each operating market.

The ledger schema enforces balanced double-entry postings at transaction commit through deferred PostgreSQL constraint triggers. Every ledger transaction must contain entries, and debit totals must equal credit totals separately for each currency. Ledger entries cannot be moved between journal transactions. Migration `0004_immutable_ledger.sql` also rejects updates and deletions of committed journal headers and entries; corrections must use compensating journal transactions.


## Dashboard

A React + TypeScript operations dashboard lives in `dashboard/`. It provides sandbox organisation onboarding, payment and invoice views, provider health, invoice reconciliation, API-key creation, scoped permissions, rotation and revocation, webhook management, tenant-scoped audit history, and provider settlement batch import from CSV or JSON, downloadable CSV template, late-payment reprocessing, manual line resolution, and line review.

```bash
cd dashboard
cp .env.example .env
npm install
npm run dev
```

The dashboard defaults to `http://localhost:8080` for the API. Set `VITE_API_URL` to override it. See [the integration quickstart](docs/quickstart.md) and [OpenAPI contract](docs/openapi.yaml).

The dashboard is an early sandbox console. API-key lifecycle controls, least-privilege scopes, webhook endpoint management, a read-only audit history page, and the initial settlement import/list/detail API are implemented for PostgreSQL-backed sandbox accounts. The audit page records organisation creation, API-key creation/rotation/revocation, webhook endpoint configuration changes, automatic late-invoice reconciliation, and manual payment matching; it is not yet a complete compliance audit of every payment or settlement operation. The worker must be run as a separate process with the same database and encryption key as the API. Real user authentication, provider-side unknown-outcome resolution, and live payment-provider connections are not yet implemented.


### PostgreSQL integration checks

The Rust CI job runs against PostgreSQL 16. The integration tests apply the real migrations and verify ledger balancing and immutability, tenant-scoped webhook records and duplicate prevention, and that concurrent workers skip rows already locked by another worker. These checks do not replace end-to-end payment, restart-recovery, delivery-to-a-real-endpoint, or concurrent-payment testing.
