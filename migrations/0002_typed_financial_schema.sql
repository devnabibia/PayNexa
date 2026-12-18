-- Typed PayNexa schema foundation. Kept alongside the legacy records table so
-- existing prototype data remains readable while the application migrates.
create table if not exists organizations (
    id text primary key,
    name text not null check (length(trim(name)) > 0),
    webhook_secret_hash text,
    created_at timestamptz not null default now()
);

create table if not exists api_keys (
    id uuid primary key,
    organization_id text not null references organizations(id) on delete cascade,
    key_hash text not null unique,
    label text not null default 'default',
    last_used_at timestamptz,
    revoked_at timestamptz,
    created_at timestamptz not null default now()
);
create index if not exists api_keys_org_idx on api_keys(organization_id);

create table if not exists invoices (
    id text primary key,
    organization_id text not null references organizations(id) on delete cascade,
    reference text not null,
    customer_reference text,
    amount_minor bigint not null check (amount_minor > 0),
    amount_paid_minor bigint not null default 0 check (amount_paid_minor >= 0),
    currency char(3) not null default 'KES',
    status text not null default 'open'
        check (status in ('open', 'partially_paid', 'paid', 'overpaid', 'void')),
    created_at timestamptz not null default now(),
    updated_at timestamptz not null default now(),
    unique (organization_id, reference),
    unique (id, organization_id)
);
create index if not exists invoices_org_created_idx
    on invoices(organization_id, created_at desc);

create table if not exists payments (
    id text primary key,
    organization_id text not null references organizations(id) on delete cascade,
    invoice_id text,
    amount_minor bigint not null check (amount_minor > 0),
    currency char(3) not null,
    reference text,
    provider text,
    provider_reference text,
    status text not null
        check (status in ('pending', 'processing', 'succeeded', 'failed', 'cancelled', 'reversed')),
    reconciliation_status text not null default 'pending'
        check (reconciliation_status in ('pending', 'matched', 'partial', 'overpaid', 'unmatched', 'exception')),
    created_at timestamptz not null default now(),
    updated_at timestamptz not null default now(),
    foreign key (invoice_id, organization_id) references invoices(id, organization_id),
    unique (id, organization_id)
);
create index if not exists payments_org_created_idx
    on payments(organization_id, created_at desc);
create index if not exists payments_org_reference_idx
    on payments(organization_id, reference);
create index if not exists payments_recon_idx
    on payments(organization_id, reconciliation_status, created_at);

create table if not exists payment_attempts (
    id uuid primary key,
    payment_id text not null,
    organization_id text not null references organizations(id) on delete cascade,
    provider text not null,
    status text not null check (status in ('started', 'succeeded', 'failed', 'unknown')),
    provider_reference text,
    failure_code text,
    failure_message text,
    created_at timestamptz not null default now(),
    foreign key (payment_id, organization_id) references payments(id, organization_id)
);
create index if not exists payment_attempts_payment_idx on payment_attempts(payment_id);

-- A unique key per tenant prevents duplicate processing across app instances.
create table if not exists idempotency_keys (
    organization_id text not null references organizations(id) on delete cascade,
    idempotency_key text not null,
    request_hash text not null,
    payment_id text,
    response_status integer,
    response_body jsonb,
    created_at timestamptz not null default now(),
    expires_at timestamptz,
    primary key (organization_id, idempotency_key),
    foreign key (payment_id, organization_id) references payments(id, organization_id)
);

create table if not exists webhook_events (
    id text primary key,
    organization_id text not null references organizations(id) on delete cascade,
    event_type text not null,
    payload jsonb not null,
    signature text not null,
    delivery_status text not null default 'pending'
        check (delivery_status in ('pending', 'delivering', 'delivered', 'retrying', 'failed')),
    attempts integer not null default 0 check (attempts >= 0),
    next_attempt_at timestamptz,
    delivered_at timestamptz,
    last_http_status integer,
    last_error text,
    created_at timestamptz not null default now()
);
create index if not exists webhook_delivery_queue_idx
    on webhook_events(delivery_status, next_attempt_at, created_at);

create table if not exists provider_accounts (
    id uuid primary key,
    organization_id text not null references organizations(id) on delete cascade,
    provider text not null,
    environment text not null check (environment in ('sandbox', 'live')),
    display_name text not null,
    credentials_ciphertext bytea,
    enabled boolean not null default false,
    created_at timestamptz not null default now(),
    updated_at timestamptz not null default now(),
    unique (organization_id, provider, environment, display_name)
);

-- Append-only accounting journal. Amounts are integer minor units; each journal
-- transaction must balance before it is committed by the application.
create table if not exists ledger_transactions (
    id uuid primary key,
    organization_id text not null references organizations(id) on delete cascade,
    payment_id text references payments(id),
    description text not null,
    created_at timestamptz not null default now(),
    foreign key (payment_id, organization_id) references payments(id, organization_id),
    unique (id, organization_id)
);
create table if not exists ledger_entries (
    id uuid primary key,
    transaction_id uuid not null,
    organization_id text not null references organizations(id) on delete cascade,
    account_code text not null,
    direction text not null check (direction in ('debit', 'credit')),
    amount_minor bigint not null check (amount_minor > 0),
    currency char(3) not null,
    created_at timestamptz not null default now(),
    foreign key (transaction_id, organization_id) references ledger_transactions(id, organization_id) on delete restrict
);
create index if not exists ledger_entries_org_idx
    on ledger_entries(organization_id, created_at desc);
create index if not exists ledger_entries_transaction_idx
    on ledger_entries(transaction_id);

create table if not exists audit_logs (
    id uuid primary key,
    organization_id text not null references organizations(id) on delete cascade,
    actor_type text not null,
    actor_id text,
    action text not null,
    resource_type text not null,
    resource_id text,
    metadata jsonb not null default '{}'::jsonb,
    created_at timestamptz not null default now()
);
create index if not exists audit_logs_org_created_idx
    on audit_logs(organization_id, created_at desc);
