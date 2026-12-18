# PayNexa

**Financial infrastructure for African businesses and fintechs.**

PayNexa is an API-first payment orchestration and reconciliation platform. It is designed to give businesses one integration surface for multiple payment providers, normalized transaction states, reliable webhooks, and settlement visibility.

> Current status: early prototype. The included M-Pesa, Airtel Money, and card adapters are deterministic sandboxes, not live payment integrations. Do not use this service to move real money or store production financial data.

## Current prototype

- Multi-tenant organization creation and bearer API keys
- Provider selection and sandbox failover
- Payment and invoice endpoints
- Idempotency-key support in the in-memory domain model
- Basic invoice reconciliation
- HMAC-SHA256 event signatures
- Optional PostgreSQL persistence

## Run locally

```bash
cargo run
```

The API listens on port `8080` by default. Without `DATABASE_URL`, the prototype uses in-memory storage and loses data on restart.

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

## Roadmap

1. Replace generic JSON-record persistence with typed relational tables and database-enforced tenant isolation.
2. Make payment creation and idempotency atomic under concurrent requests.
3. Add durable webhook delivery, retries, signing verification examples, and delivery logs.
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
