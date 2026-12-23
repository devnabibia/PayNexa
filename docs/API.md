# PayNexa API

PayNexa is a multi-tenant payment orchestration API. All amounts are integer minor units (for KES, cents); never send floating-point monetary values. API responses and sandbox outcomes are not evidence of a real-world funds transfer.

## Base URL

Use the deployed service URL as the base URL. The local default is `http://localhost:8080`.

## Authentication

Create an organization with `POST /v1/organizations` and the operator-only `X-Provisioning-Token: <PROVISIONING_TOKEN>` header. The server must have `PROVISIONING_TOKEN` configured; otherwise organization creation returns `503` and remains disabled. The response contains an API key and webhook secret; store both securely because the API key is only returned at creation. For all other `/v1/*` routes, send `Authorization: Bearer <api_key>`.

API keys are stored as SHA-256 hashes; webhook secrets are currently persisted in the application record and must be protected by database access controls. The provisioning token is a single operator secret, not a user identity or a substitute for a full onboarding and role-based access-control system.

## Endpoints

### `GET /health`
Returns service liveness: `{ "status": "ok" }`.

### `POST /v1/organizations`
Request: `{ "name": "Example Business" }`

Creates a tenant and returns `org_id`, `api_key`, and `webhook_secret`.

### `GET /v1/providers`
Lists the sandbox providers and their configured availability for the authenticated tenant.

### `POST /v1/providers/{id}/health`
Request: `{ "up": false }`

Sets sandbox availability for `mpesa`, `airtel`, or `card` for the current tenant.

### `POST /v1/invoices`
Request: `{ "reference": "INV-100", "amount": 125000, "customer": "Example Customer" }`

Creates an invoice. `reference` must be unique within the tenant.

### `GET /v1/invoices`
Lists invoices belonging to the authenticated tenant.

### `POST /v1/payments`
Headers: `Authorization`, optional `Idempotency-Key`. Keys are scoped to the tenant and bound to a SHA-256 fingerprint of the full payment request. Replaying the same key with the same payload returns the original payment; reusing it with a different payload returns `409 Conflict`. Keep keys unique per logical payment attempt.

Request:

```json
{
  "amount": 125000,
  "currency": "KES",
  "reference": "INV-100",
  "phone": "+254700000001",
  "routing": { "prefer": ["mpesa", "airtel", "card"], "failover": true }
}
```

Creates a sandbox payment, records provider attempts, and reconciles successful payments against a matching invoice reference. The default currency is KES. Provider routing and all payment outcomes are simulated in this version. A legacy idempotency record created before request fingerprints were stored cannot be safely replayed and will return `409 Conflict`; submit a new key after verifying the original payment.

### `GET /v1/payments` and `GET /v1/payments/{id}`
List tenant payments or retrieve one payment owned by the authenticated tenant.

### `GET /v1/reconciliation`
Returns matched, partial, overpaid and unmatched counts, review items, and provider attempt statistics.

### `POST /v1/reconciliation/run`
Retries reconciliation for successful unmatched payments whose invoice has since been created.

### `GET /v1/events`
Lists tenant events with HMAC-SHA256 signatures. This version records events but does not deliver webhooks over HTTP.

### `GET /v1/ledger`
Returns the authenticated tenant’s immutable double-entry journals from PostgreSQL. Each successful sandbox payment capture posts a debit to provider clearing and a matching credit to merchant payable. The endpoint returns `503` when PostgreSQL is not configured. These entries represent sandbox accounting records, not confirmation of external settlement.

## Sandbox behaviour

- M-Pesa sandbox declines phone numbers ending in `99`.
- Airtel sandbox declines phone numbers ending in `77`.
- Card sandbox declines amounts above `1,000,000` minor units.
- Failover attempts the next configured adapter when an earlier adapter is unavailable or declines.

These deterministic outcomes are for development and automated tests only. No real provider credentials, settlement, refunds, chargebacks, or live card processing are implemented.

## Production readiness gaps

Before handling real funds, implement and independently test: authenticated organization provisioning; persistent relational tenant, payment, invoice, idempotency and event tables; transaction-safe idempotency and invoice balance updates; durable webhook delivery with retries and replay protection; real provider integrations and signed callbacks; refund/chargeback flows; rate limiting and abuse controls; structured audit logs and metrics; secrets rotation; backups and restore drills; PCI DSS scope assessment for any card data; and operational/security review. Never store raw card numbers or CVV.
