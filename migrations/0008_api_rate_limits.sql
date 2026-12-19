-- Shared per-key request windows so limits apply across API instances.
create table if not exists api_rate_limits (
    key_hash text primary key,
    window_started_at timestamptz not null,
    request_count integer not null check (request_count >= 0),
    updated_at timestamptz not null default now()
);
