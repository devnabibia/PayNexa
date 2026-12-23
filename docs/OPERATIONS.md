# PayNexa Operations Runbook

This runbook applies to the current sandbox development release. It is not a live-money operating procedure.

## Deployment prerequisites

- PayNexa uses the existing Inventra Supabase Postgres project through a dedicated `paynexa` schema. The app sets `search_path` to `paynexa, extensions` on every SQLx pooled connection. Never point PayNexa at `public` or Inventra's `erp` schema.
- Configure `DATABASE_URL` and a high-entropy `PROVISIONING_TOKEN` as Render secret environment variables.
- Keep the Render service in Singapore to match the repository blueprint.
- Do not deploy until the database is reachable and migrations have been reviewed.
- Run a single API instance. The current in-memory domain cache is not safe for multi-instance writes.
- Confirm `GET /health` returns HTTP 200 after deployment. This is a liveness check only; it does not prove payment-provider connectivity or ledger correctness.

## Secret handling

- Never commit `.env`, database URLs, provisioning tokens, API keys, webhook secrets, or provider credentials.
- Store the organization API key and webhook secret at creation time; the API key is not returned again.
- The current release has no API-key rotation endpoint. If a tenant key is exposed, treat that tenant as compromised and disable access operationally; do not assume changing the provisioning token revokes existing keys.
- The provisioning token is an operator-wide secret. Limit access to it and rotate it after suspected exposure.
- Never log authorization headers, payment phone numbers, raw card details, CVV, or secret values.

## Deployment verification

1. Confirm the intended Git commit is on `master`.
2. Confirm GitHub Actions passes formatting, strict Clippy, unit tests, and PostgreSQL integration tests.
3. Confirm the Render service has the Inventra Supabase `DATABASE_URL` and `PROVISIONING_TOKEN`. Verify the database contains the isolated `paynexa` schema; do not change Inventra's `erp` schema.
4. Deploy and verify `GET /health`.
5. Check Render logs for successful database connection and migration startup; redact secrets from any shared logs.
6. Create a non-production test organization and execute only deterministic sandbox test payments.
7. Verify the resulting payment and ledger journal are tenant-scoped and balanced.
8. Confirm no real provider credentials or live-mode configuration are enabled.

## Failure handling

### API returns 503 after a write

The current service reports database persistence failures as 503 and keeps dirty records in process memory for a later retry. Retry the same logical payment with the same `Idempotency-Key` and identical request body. Do not create a new key until the original result has been checked. This in-memory retry protection does not survive a process restart.

### Service does not start on Render

- Verify `DATABASE_URL` exists and is valid.
- Verify the database is available and accepts connections.
- Review migration errors before attempting another deploy.
- Do not remove the startup database guard to make the service appear healthy.

### Suspected credential exposure

- Restrict access to the affected Render service and Supabase/DB project.
- Rotate the exposed database password or provisioning token using the provider dashboard.
- For exposed tenant API keys, the current product lacks self-service key revocation; this is a release blocker for production.
- Preserve relevant audit and provider logs without copying secret values into tickets.

## Restore and recovery

- Configure database backups and periodically test a restore into a separate non-production database.
- Confirm the restore includes `paynexa.records` and the `paynexa.ledger_*` tables. Do not restore PayNexa objects over Inventra's `erp` schema.
- Verify ledger journals remain balanced after restore.
- The current application has no automated disaster-recovery or replay procedure for provider callbacks because live callbacks are not implemented.

## Explicit production blockers

Do not process real funds until all of the following are completed and independently tested:

- Relational, transaction-safe persistence for tenants, payments, invoices, idempotency and event outbox.
- Concurrency-safe payment creation and invoice balance updates.
- Tenant membership, roles, scoped API keys, key rotation and revocation.
- Durable webhook delivery, bounded retries, replay protection and endpoint validation.
- Real provider integrations with signed callbacks, callback replay protection and settlement reconciliation.
- Refunds, reversals, chargebacks and compensating ledger entries.
- Rate limiting, abuse controls, structured audit logs, metrics and alerting.
- Backup/restore drills, load tests, penetration testing and security review.
- Payment-provider approval and applicable legal/compliance review, including PCI scope assessment before any cardholder data is handled.

**Current mode: sandbox simulations only. No live payment processing is supported.**
