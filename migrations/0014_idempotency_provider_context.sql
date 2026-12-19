-- Preserve non-sensitive provider attempt context when payment persistence fails.
-- Never store the phone number or the complete payment request in this table.
alter table idempotency_keys
    add column if not exists provider text,
    add column if not exists provider_reference text,
    add column if not exists provider_attempt_count integer not null default 0
        check (provider_attempt_count >= 0);
