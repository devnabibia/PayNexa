-- Durable webhook endpoint registry and per-endpoint delivery outbox.
-- Secrets must be encrypted by the application before being stored here.
create table if not exists webhook_endpoints (
    id uuid primary key,
    organization_id text not null references organizations(id) on delete cascade,
    url text not null check (url like 'https://%'),
    secret_ciphertext bytea not null,
    description text not null default '',
    enabled boolean not null default true,
    event_types text[] not null default array[]::text[],
    created_at timestamptz not null default now(),
    updated_at timestamptz not null default now(),
    unique (id, organization_id)
);
create index if not exists webhook_endpoints_org_enabled_idx
    on webhook_endpoints(organization_id, enabled);

create table if not exists webhook_deliveries (
    id uuid primary key,
    organization_id text not null references organizations(id) on delete cascade,
    endpoint_id uuid not null,
    event_id text not null references webhook_events(id) on delete cascade,
    status text not null default 'pending'
        check (status in ('pending', 'delivering', 'delivered', 'retrying', 'failed')),
    attempts integer not null default 0 check (attempts >= 0),
    next_attempt_at timestamptz not null default now(),
    locked_at timestamptz,
    delivered_at timestamptz,
    last_http_status integer,
    last_error text,
    created_at timestamptz not null default now(),
    updated_at timestamptz not null default now(),
    foreign key (endpoint_id, organization_id)
        references webhook_endpoints(id, organization_id) on delete cascade,
    unique (endpoint_id, event_id)
);
create index if not exists webhook_deliveries_due_idx
    on webhook_deliveries(next_attempt_at, created_at)
    where status in ('pending', 'retrying');
create index if not exists webhook_deliveries_org_status_idx
    on webhook_deliveries(organization_id, status, created_at desc);
