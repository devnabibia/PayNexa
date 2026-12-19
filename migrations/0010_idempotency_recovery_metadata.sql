-- Store only the minimal payment metadata needed to investigate uncertain outcomes.
-- Do not store phone numbers or the full payment request body here.
alter table idempotency_keys
    add column if not exists payment_reference text,
    add column if not exists amount_minor bigint,
    add column if not exists currency text;
