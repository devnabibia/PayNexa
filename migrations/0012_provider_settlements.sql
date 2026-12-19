create table if not exists settlement_batches (
    id uuid primary key,
    organization_id text not null references organizations(id) on delete cascade,
    provider text not null check (provider in ('mpesa', 'airtel', 'card')),
    batch_reference text not null check (length(trim(batch_reference)) between 1 and 120),
    currency char(3) not null,
    settlement_date text,
    item_count integer not null check (item_count > 0),
    gross_amount_minor bigint not null check (gross_amount_minor >= 0),
    fee_amount_minor bigint not null check (fee_amount_minor >= 0),
    net_amount_minor bigint not null check (net_amount_minor >= 0),
    check (gross_amount_minor - fee_amount_minor = net_amount_minor),
    status text not null check (status in ('matched', 'needs_review')),
    created_at timestamptz not null default now(),
    unique (organization_id, provider, batch_reference),
    unique (id, organization_id)
);

create index if not exists settlement_batches_org_created_idx
    on settlement_batches(organization_id, created_at desc);

create table if not exists settlement_items (
    id uuid primary key,
    organization_id text not null references organizations(id) on delete cascade,
    batch_id uuid not null,
    provider text not null check (provider in ('mpesa', 'airtel', 'card')),
    payment_id text,
    provider_reference text not null check (length(trim(provider_reference)) between 1 and 160),
    gross_amount_minor bigint not null check (gross_amount_minor > 0),
    fee_amount_minor bigint not null check (fee_amount_minor >= 0),
    net_amount_minor bigint not null check (net_amount_minor >= 0),
    currency char(3) not null,
    check (gross_amount_minor - fee_amount_minor = net_amount_minor),
    match_status text not null check (
        match_status in ('matched', 'missing_payment', 'ambiguous_payment',
                         'amount_mismatch', 'currency_mismatch', 'exception')
    ),
    created_at timestamptz not null default now(),
    foreign key (batch_id, organization_id)
        references settlement_batches(id, organization_id) on delete cascade,
    foreign key (payment_id, organization_id)
        references payments(id, organization_id),
    unique (batch_id, provider_reference),
    unique (organization_id, provider, provider_reference)
);

create index if not exists settlement_items_batch_idx
    on settlement_items(organization_id, batch_id, match_status);
create index if not exists settlement_items_payment_idx
    on settlement_items(payment_id) where payment_id is not null;
