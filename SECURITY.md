# Security policy

## Reporting a vulnerability

Do not disclose security vulnerabilities in public issues. Contact the repository maintainer privately through the contact method on the GitHub profile and include reproduction steps, affected endpoints, and impact. Do not include real customer data or payment credentials.

## Current security status

PayNexa is an early sandbox prototype, not a production payment service. Do not submit real payment credentials, personal financial data, or live customer information.

Known production blockers include:

- Sandbox organisation creation is unauthenticated and has no abuse throttling.
- API keys are hashed for lookup, but key creation, rotation, revocation, scopes, and last-used tracking are not yet implemented.
- The active application persistence path uses a generic JSONB record table and process-local state; the typed financial schema is a foundation, not yet the active repository layer.
- Idempotency is process-local and is not atomic across multiple service instances.
- Webhook endpoint registration/listing is tenant-authenticated and endpoint signing secrets are encrypted with AES-256-GCM using `WEBHOOK_ENCRYPTION_KEY` (a 32-byte hex key). The API rejects non-HTTPS URLs, embedded credentials/fragments, localhost/local names, and private literal IP addresses. The standalone worker resolves destinations immediately before sending, rejects any non-public resolved address, pins the resolved addresses for the request, disables redirects and proxies, applies request timeouts, signs each delivery with a timestamp, and retries with bounded exponential backoff. Payment event fan-out is enqueued in the payment database transaction. Endpoint ownership verification, receiver-side replay protection, DNS rebinding regression tests, and production worker deployment remain outstanding. Do not treat registration-time checks alone as complete SSRF protection; the worker's DNS checks are mandatory.
- Provider adapters are deterministic simulations; no live payment network is contacted.
- The legacy webhook signing secret remains in compatibility application state and requires managed encryption before production.
- Production CORS policy, rate limiting, request size limits, structured audit logging, and monitoring require hardening.

## Before production

Require a security review, threat model, tenant-isolation tests, database transaction and concurrency tests, credential encryption and rotation, webhook SSRF defenses and signature verification, provider certification, backup/restore drills, incident response procedures, and legal/regulatory review in every launch market.


## Organisation signup

When `DATABASE_URL` is configured, organisation creation is disabled unless `PAYNEXA_SIGNUP_TOKEN` is set to a private value of at least 32 characters. Clients must send the matching `X-PayNexa-Signup-Token` header. Keep this value out of source control, browser build-time configuration, logs, and public issue reports. Rotate it by updating the API environment and sharing the replacement only with approved sandbox users.

This is an invite-only sandbox gate, not an account system. Before production, replace it with proper user authentication, tenant ownership, role-based access control, registration approvals, and abuse monitoring.
