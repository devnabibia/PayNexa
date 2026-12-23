# Security Policy

## Supported deployment status

PayNexa is currently an early-stage development project. It is not a production payment processor and must not be used to handle real funds, production credentials, or cardholder data.

## Reporting a vulnerability

Please do not publish exploit details or sensitive customer information in a public issue. Contact the repository maintainer privately through the contact options on the GitHub profile and include a concise impact description and reproduction steps.

## Current security limitations

- Organization creation now requires an operator-configured `PROVISIONING_TOKEN`; a complete onboarding workflow, rate limiting and role-based access control are still outstanding.
- There is no user login, role-based access control, API-key rotation or scoped key management yet.
- Provider adapters are simulations; live credentials and signed provider callbacks are not implemented.
- Events are stored but webhook delivery, retries and replay protection are not implemented.
- PostgreSQL persistence currently uses a generic JSONB record store, not an immutable double-entry ledger.
- Rate limiting, structured audit logging, security monitoring and recovery drills remain outstanding.

Never submit real API keys, passwords, payment card numbers, CVVs, or production personal data to this repository.
