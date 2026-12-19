# PayNexa API quickstart

PayNexa currently exposes a **sandbox prototype API**. The built-in M-Pesa, Airtel Money and card adapters are deterministic simulations; they do not contact payment networks and do not move real money.

## 1. Configure and start the API

The API listens on `http://localhost:8080`. Set `DATABASE_URL` to a PostgreSQL connection string to enable typed financial persistence and compatibility storage for prototype-only state. API key management, scopes, and webhook delivery records require PostgreSQL. Without it, prototype data is held in memory and is lost on restart.

For PostgreSQL-backed mode, configure the signup token and encryption key **before** starting the API. The encryption key must be 64 hexadecimal characters representing 32 random bytes. It protects both organisation event-signing secrets and webhook endpoint secrets. Keep the same key across restarts and back it up securely.

Bash:

```bash
export DATABASE_URL="postgres://user:password@localhost:5432/paynexa"
export PAYNEXA_SIGNUP_TOKEN="$(openssl rand -hex 32)"
export WEBHOOK_ENCRYPTION_KEY="$(openssl rand -hex 32)"
```

PowerShell:

```powershell
$env:DATABASE_URL = "postgres://user:password@localhost:5432/paynexa"
$inviteBytes = New-Object byte[] 32
[System.Security.Cryptography.RandomNumberGenerator]::Fill($inviteBytes)
$env:PAYNEXA_SIGNUP_TOKEN = [Convert]::ToHexString($inviteBytes).ToLower()
$keyBytes = New-Object byte[] 32
[System.Security.Cryptography.RandomNumberGenerator]::Fill($keyBytes)
$env:WEBHOOK_ENCRYPTION_KEY = [Convert]::ToHexString($keyBytes).ToLower()
```

Then start from the repository root:

```bash
cargo run
```

## 2. Create a sandbox organisation

In in-memory local development, organisation creation is open for convenience. When `DATABASE_URL` is configured, signup requires the `PAYNEXA_SIGNUP_TOKEN` set above. Provide that token in the dashboard signup form, or send it as `X-PayNexa-Signup-Token`:

```bash
curl -X POST http://localhost:8080/v1/organizations \
  -H 'Content-Type: application/json' \
  -H 'X-PayNexa-Signup-Token: YOUR_INVITE_TOKEN' \
  -d '{"name":"Example SACCO"}'
```

The response includes `org_id`, `api_key`, and `webhook_secret`. Save the API key and webhook secret securely; the organisation signing secret is encrypted in PostgreSQL and returned only at creation. Existing sandbox organisations with legacy plaintext secrets are migrated to encrypted storage on startup. The API will fail startup if it cannot encrypt or decrypt an existing organisation secret, so set the correct `WEBHOOK_ENCRYPTION_KEY` before upgrading. Do not commit credentials or expose invite tokens in frontend production code. This shared invite-token gate is intended for controlled sandbox access; production onboarding still needs real user authentication, approval workflows, and abuse monitoring.

## 3. Make an authenticated request

Use the returned API key as a bearer token:

```bash
curl http://localhost:8080/v1/providers \
  -H 'Authorization: Bearer YOUR_API_KEY'
```

## 4. Manage API keys

API key listing, creation, rotation, and revocation require PostgreSQL. The dashboard exposes the same controls under **API keys**. Full secrets are never retrievable after creation; only the prefix is shown in the key list.

Create a separate key for an integration:

```bash
curl -X POST http://localhost:8080/v1/api-keys \
  -H 'Authorization: Bearer YOUR_API_KEY' \
  -H 'Content-Type: application/json' \
  -d '{"label":"Website integration","scopes":["payments:read","payments:write"]}'
```

An empty or omitted `scopes` array grants all sandbox permissions. For least privilege, specify only the permissions the integration needs, such as `payments:read` and `payments:write`. The available scopes are `payments:read/write`, `invoices:read/write`, `providers:read/write`, `reconciliation:read/write`, `events:read`, `webhooks:read/write`, `api_keys:read/write`, and `audit_logs:read`. A restricted key cannot access routes outside its granted permissions.

List key metadata:

```bash
curl http://localhost:8080/v1/api-keys \
  -H 'Authorization: Bearer YOUR_API_KEY'
```

Rotate a key using its ID from the list. The old key is revoked in the same transaction that creates the replacement:

```bash
curl -X POST http://localhost:8080/v1/api-keys/KEY_ID/rotate \
  -H 'Authorization: Bearer YOUR_API_KEY'
```

Revoke a different key:

```bash
curl -X DELETE http://localhost:8080/v1/api-keys/KEY_ID \
  -H 'Authorization: Bearer YOUR_API_KEY'
```

Copy newly returned credentials immediately and update every integration before removing the remaining valid access key. Do not revoke the key currently used by the dashboard; use **Rotate** for that key so the dashboard can switch to the replacement automatically.

## 5. Review audit history

The dashboard's **Audit logs** page and the read-only API endpoint show recent organisation setup, API-key lifecycle, and webhook configuration changes. The endpoint returns the latest 100 events and requires the `audit_logs:read` permission:

```bash
curl http://localhost:8080/v1/audit-logs \
  -H 'Authorization: Bearer YOUR_API_KEY'
```

This is a control-plane audit trail, not yet a complete record of every payment, settlement, or user action.

## 6. Create an invoice

Amounts are integer minor units (for KES, cents):

```bash
curl -X POST http://localhost:8080/v1/invoices \
  -H 'Authorization: Bearer YOUR_API_KEY' \
  -H 'Content-Type: application/json' \
  -d '{"reference":"INV-1001","amount":250000,"customer":"Example customer"}'
```

## 7. Initiate a sandbox payment

Use a unique idempotency key for each logical payment. The `Idempotency-Key` header is mandatory whenever PostgreSQL is configured; in-memory local development keeps it optional. Repeating a completed request with the same key and payload returns the original payment; reusing that key with a different payload returns HTTP 409. A duplicate while the original request is processing also returns HTTP 409.

If the provider call may have run but PostgreSQL could not commit the result, PayNexa keeps the reservation in an `unknown` state. A reservation still in `processing` for more than five minutes is also changed to `unknown`. Reusing an unknown key will **not** start another provider attempt. Check the provider's status through its official status-query/support channel and resolve the payment operationally before taking any further action. A self-service unknown-outcome recovery endpoint is not implemented yet:

```bash
curl -X POST http://localhost:8080/v1/payments \
  -H 'Authorization: Bearer YOUR_API_KEY' \
  -H 'Idempotency-Key: order-1001-payment' \
  -H 'Content-Type: application/json' \
  -d '{"amount":250000,"currency":"KES","reference":"INV-1001","phone":"+254700000001","routing":{"prefer":["mpesa"],"failover":true}}'
```

## 8. Read payments and reconciliation

- `GET /v1/idempotency/unknown` — list tenant-scoped payment requests whose provider outcome could not be confirmed after persistence failure. The response contains the idempotency key, a request fingerprint, merchant reference (if supplied), amount, currency, last attempted provider, a successful provider transaction reference when available, provider attempt count, and creation time; it does not include a phone number or the full request body. Provider references are investigation metadata, not proof of settlement. Confirm the outcome with the provider before retrying or taking manual action. Use a non-sensitive order/reference code here—do not place customer names, phone numbers, or account numbers in the merchant reference. This requires the `reconciliation:read` scope. Check each idempotency key with the provider before taking any manual action; PayNexa will not automatically retry it.


- `GET /v1/payments` — list tenant payments
- `GET /v1/payments/{id}` — retrieve one payment
- `GET /v1/reconciliation` — database-backed reconciliation counts, provider performance, and payments requiring review (including currency exceptions)
- `POST /v1/reconciliation/run` — re-check previously unmatched payments and persist invoice/payment updates. On PostgreSQL, the run locks affected rows and commits invoice balances, payment statuses, audit records, and signed reconciliation webhook events together. Currency mismatches are flagged as exceptions for manual review.
- `POST /v1/reconciliation/{id}/match` — manually link an unmatched or currency-exception payment to an organisation-owned invoice using `{"invoice_reference":"INV-1001"}`. The payment must have succeeded and the invoice currency must match. The invoice balance, payment state, signed webhook event, and audit record are committed together.
- `GET /v1/events` — read generated event records and signatures

All these endpoints require the bearer API key.

## 9. Import a provider settlement batch

Settlement imports require PostgreSQL and an API key with `settlements:write`. In the dashboard, choose a CSV file or edit the parsed JSON lines before submitting. The downloadable `/settlement-template.csv` shows the required headers. The parser accepts CSV files up to 2 MB and 1,000 records. Each line contains the provider transaction reference and amounts in minor units. Gross minus fee must equal net. PayNexa matches the provider reference against successful payments for the same organisation and provider.

```bash
curl http://localhost:8080/v1/settlements \
  -H 'Authorization: Bearer YOUR_API_KEY' \
  -H 'Content-Type: application/json' \
  -d '{
    "provider":"mpesa",
    "batch_reference":"MPESA-SETTLEMENT-2026-12-18",
    "currency":"KES",
    "settlement_date":"2026-12-18",
    "items":[
      {
        "provider_reference":"QWERTY123",
        "gross_amount_minor":250000,
        "fee_amount_minor":2500,
        "net_amount_minor":247500
      }
    ]
  }'
```

The response identifies matched payments and review outcomes: `missing_payment`, `ambiguous_payment`, `amount_mismatch`, `currency_mismatch`, or `exception`. Re-importing a batch or reusing a provider reference is rejected to prevent duplicate settlement entries.

Use `GET /v1/settlements` to list recent batches and `GET /v1/settlements/{id}` for the batch and its individual line results. These endpoints require `settlements:read`. Importing a batch also records a signed `settlement.batch.imported` event and an audit entry in the same database transaction.

When a payment arrives after its settlement statement, recheck unresolved lines without re-importing the batch:

```bash
curl -X POST http://localhost:8080/v1/settlements/YOUR_BATCH_ID/reprocess \
  -H 'Authorization: Bearer YOUR_API_KEY'
```

Reprocessing only checks unresolved lines, updates the batch status and match counts, and records `settlement.batch.reprocessed` plus an audit entry transactionally. It never creates a second settlement batch.

To resolve an ambiguous or reference-mismatch line manually, select a successful payment ID from the same organisation and provide a reason. The provider, gross amount, and currency must still match; this action cannot override financial mismatches:

```bash
curl -X POST http://localhost:8080/v1/settlements/YOUR_BATCH_ID/items/YOUR_ITEM_ID/match \
  -H 'Authorization: Bearer YOUR_API_KEY' \
  -H 'Content-Type: application/json' \
  -d '{"payment_id":"PAYMENT_ID","reason":"Verified against provider settlement receipt"}'
```

Manual resolution records `settlement.item.manually_matched` and its audit record in the same transaction.

## 10. Run the dashboard

```bash
cd dashboard
cp .env.example .env
npm install
npm run dev
```

Set `VITE_API_URL` to the API origin if it is not running on localhost:8080.

## 11. Register a webhook endpoint

PostgreSQL and a 32-byte encryption key are required. Set `WEBHOOK_ENCRYPTION_KEY` to 64 hexadecimal characters. Never commit the key.

Register an HTTPS destination using the same bearer API key:

```bash
curl -X POST http://localhost:8080/v1/webhooks \
  -H 'Authorization: Bearer YOUR_API_KEY' \
  -H 'Content-Type: application/json' \
  -d '{"url":"https://example.com/payments/webhook","description":"Payments listener","event_types":["payment.succeeded","payment.failed"]}'
```

The response returns a signing secret once. Store it securely; the database stores only AES-256-GCM ciphertext. List configured endpoints with `GET /v1/webhooks`. Payment events are written to the delivery outbox in the same PostgreSQL transaction as the payment. To process deliveries locally, start a second process after setting `DATABASE_URL` and `WEBHOOK_ENCRYPTION_KEY`:

```bash
cargo run --release --bin webhook_worker
```

The worker retries failed requests with bounded backoff. PayNexa does not implement endpoint ownership verification. A reference Go receiver is provided below to demonstrate receiver-side signature verification and replay protection.

## API request limits

When PostgreSQL is configured, authenticated API keys are limited to **120 requests per database minute** by default. Configure `PAYNEXA_RATE_LIMIT_PER_MINUTE` to change the per-key limit (valid range: 1–10,000). Limits are stored in PostgreSQL and apply across API instances. Responses that exceed the limit return HTTP `429` with a `Retry-After: 60` header. In-memory mode without PostgreSQL does not provide this shared rate limiter.

## Production limitations

Do not use this prototype to collect real customer funds. Before production, PayNexa still needs durable database-backed domain repositories, unknown-outcome recovery and reconciliation, authenticated organisation onboarding, provider callback verification, live provider certification, observability, backup/restore testing, independent security review, and legal/regulatory review for each market. Use licensed payment providers and obtain required approvals before processing live transactions.


## Webhook delivery worker

The API requires PostgreSQL and `WEBHOOK_ENCRYPTION_KEY` (64 hexadecimal characters representing 32 random bytes) to register endpoints. Generate a key with:

```powershell
$bytes = New-Object byte[] 32
[System.Security.Cryptography.RandomNumberGenerator]::Fill($bytes)
($bytes | ForEach-Object { $_.ToString('x2') }) -join ''
```

Use the same key for the API and worker. Losing or changing it makes existing endpoint secrets undecryptable; rotate endpoint secrets as part of a controlled key-rotation procedure.

Run the worker in a second terminal:

```bash
cargo run --release --bin webhook_worker
```

The worker polls PostgreSQL, claims jobs with `FOR UPDATE SKIP LOCKED`, sends the JSON event body, and signs the exact body bytes using HMAC-SHA256 over `timestamp.body`. Headers:

- `PayNexa-Event`: event type
- `PayNexa-Delivery`: stable delivery ID (use it as the receiver idempotency key)
- `PayNexa-Timestamp`: Unix timestamp in seconds
- `PayNexa-Signature`: `t=<timestamp>,v1=<hex HMAC>`

The receiver should reject stale timestamps, compare signatures in constant time, and deduplicate delivery IDs. Receiver-side replay protection is not supplied by the sender.

## 12. Run the reference Go webhook receiver

The repository includes a receiver at `examples/webhook-receiver-go`. It verifies the exact raw request body using HMAC-SHA256, rejects timestamps more than five minutes from the receiver clock, checks that the event header matches the signed JSON body, and stores each `PayNexa-Delivery` ID in PostgreSQL. A duplicate delivery receives HTTP `200`; a new delivery receives HTTP `202`. Invalid signatures receive HTTP `401`.

Apply the receiver inbox table to the PostgreSQL database that the receiver will use (this may be separate from PayNexa):

```powershell
psql $env:DATABASE_URL -f examples/webhook-receiver-go/schema.sql
```

Run the receiver from the repository root:

```powershell
Set-Location examples/webhook-receiver-go
go mod tidy
go test ./...
$env:PAYNEXA_WEBHOOK_SECRET = "PASTE_THE_SIGNING_SECRET_RETURNED_BY_PAYNEXA"
$env:PORT = "8081"
go run .
```

Register the receiver in PayNexa at `https://YOUR_PUBLIC_HOST/webhooks/paynexa` and paste the one-time `signing_secret` returned by `POST /v1/webhooks` into `PAYNEXA_WEBHOOK_SECRET`. PayNexa requires a publicly routable HTTPS destination; `localhost` and private addresses are rejected. For local testing, expose port `8081` through a trusted HTTPS tunnel and use its public HTTPS URL.

The sample stores the verified event in an inbox table and acknowledges duplicates. In a real integration, perform business updates in the same database transaction as the inbox insert, or create an outbox row in that transaction before acknowledging. Avoid non-idempotent external side effects directly in the HTTP handler. Keep the signing secret private and rotate it in the PayNexa dashboard if exposed.

This is an integration example, not a managed receiver or an endpoint-ownership verification service. Each integrator remains responsible for deployment security, monitoring, retention, and business processing.

The Render Blueprint provisions the API, dashboard, and PostgreSQL database. Before creating organisations, set `PAYNEXA_SIGNUP_TOKEN` on the API service to a private random value of at least 32 characters. For a newly created service, Render prompts for the Blueprint's `sync: false` value. For an API service that already exists, add this variable manually: open the API service in the Render Dashboard, choose **Environment**, add `PAYNEXA_SIGNUP_TOKEN`, and save/deploy the change. Render only prompts for `sync: false` values during initial Blueprint creation; later Blueprint syncs do not add the value to existing services. The signup endpoint returns an error until the token is configured. `PAYNEXA_RATE_LIMIT_PER_MINUTE` defaults to 120. Also configure `WEBHOOK_ENCRYPTION_KEY` (64 hex characters) before registering webhook endpoints. Never put these secrets in the dashboard's `VITE_*` variables.

The Blueprint intentionally does not create a worker because background workers are not available on the Free compute plan. Create a separate Background Worker using the same repository/branch and Dockerfile, set the Docker command to `/usr/local/bin/webhook_worker`, and attach the same `DATABASE_URL` and `WEBHOOK_ENCRYPTION_KEY` values as the API. This requires paid worker compute. The API/dashboard can be deployed independently for sandbox exploration, but webhook deliveries remain queued until a worker is running.
