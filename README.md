# PayNexa by Nabibia Systems

PayNexa is a Rust-based payment orchestration and reconciliation platform for businesses and software platforms. It provides a unified API for payment initiation, provider routing, transaction tracking, invoice matching and event records.

> **Development status:** this repository is an early-stage sandbox foundation. The M-Pesa, Airtel Money and card adapters are simulated. It is not approved or ready to process real funds.

## Technology

- Rust 2021, Axum and Tokio
- PostgreSQL with SQLx migrations
- HMAC-SHA256 event signatures
- Docker and Render deployment blueprint
- GitHub Actions: formatting, Clippy and tests

## Run locally

```bash
cargo run
```

The API listens on port 8080 by default. Without `DATABASE_URL`, local development uses in-memory state and data is lost on restart. On Render, startup fails closed when `DATABASE_URL` is missing, preventing accidental deployment with volatile payment state.

With PostgreSQL (the application sets `search_path` to the isolated `paynexa` schema on every pooled connection):

```powershell
$env:DATABASE_URL="postgres://user:password@localhost:5432/paynexa"
cargo run
```

Run checks:

```bash
cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test --all-targets
```

## API overview

- `GET /health`
- `POST /v1/organizations`
- `GET /v1/providers`
- `POST /v1/providers/{id}/health`
- `POST/GET /v1/invoices`
- `POST/GET /v1/payments`
- `GET /v1/payments/{id}`
- `GET /v1/reconciliation`
- `POST /v1/reconciliation/run`
- `GET /v1/events`
- `GET /v1/ledger` (requires PostgreSQL)

Organization creation requires the operator-only `X-Provisioning-Token` header and a configured `PROVISIONING_TOKEN`; all other `/v1` endpoints require a bearer API key. See [API documentation](docs/API.md) for request examples, sandbox behaviour and security limitations.

## Render deployment

The Render blueprint creates only the API service in Singapore. It deliberately does not provision a database. Before the first deploy, use the Inventra Supabase project's PostgreSQL connection string for `DATABASE_URL` and set a strong `PROVISIONING_TOKEN` in the service environment. The application explicitly sets `search_path` to `paynexa, extensions` for every database connection; all PayNexa migrations and tables are created inside `paynexa`, not `public` or `erp`. Do not point PayNexa at another product's database. Render startup fails if its database connection string is missing.

## Architecture and roadmap

See [Architecture](docs/ARCHITECTURE.md) for the target modules, non-negotiable financial invariants and delivery order.

## Important security notice

Organization creation is disabled unless an operator configures `PROVISIONING_TOKEN`; protect this secret and rotate it if exposed. The application domain store still uses JSONB records and process-local state; the PostgreSQL double-entry journal records successful sandbox captures, but is not yet a complete settlement ledger. Event records are not yet delivered as webhooks, and provider adapters are simulations. Run one application instance only; multi-instance concurrency and live-money processing are not supported. Do not use real customer funds or cardholder data with this version.

**Developed by Nabibia Systems.**
