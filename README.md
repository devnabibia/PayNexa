# Nabibia Connect (core)

Multi-tenant payment orchestration and reconciliation API in Rust (axum + tokio).

    cargo run            # PORT defaults to 8080; in-memory unless DATABASE_URL is set
    DATABASE_URL=postgres://... cargo run   # migrations run on startup, state reloads after restart
    cargo test

## Endpoints (Bearer API key, except organizations and health)
- POST /v1/organizations  -> org_id, api_key, webhook_secret
- GET  /v1/providers; POST /v1/providers/:id/health {"up":false}
- POST/GET /v1/invoices
- POST/GET /v1/payments (Idempotency-Key header), GET /v1/payments/:id
- GET /v1/reconciliation, POST /v1/reconciliation/run
- GET /v1/events (HMAC-SHA256 signed payloads)

## Sandbox adapters
M-Pesa declines phones ending 99, Airtel ending 77, cards decline above 1,000,000.

## Not yet built
Typed relational tables (state is stored as one JSONB record per object), real provider adapters, webhook delivery with retries,
Redpanda/Redis, fraud rules. Deploy with the Dockerfile and render.yaml.
