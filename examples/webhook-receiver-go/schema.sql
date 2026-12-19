-- Apply this schema to the receiver application's PostgreSQL database.
-- Keep this table in the same transaction as the receiver's business updates.
create table if not exists paynexa_received_webhooks (
    delivery_id text primary key check (length(delivery_id) between 1 and 160),
    event_type text not null check (length(event_type) between 1 and 160),
    payload jsonb not null,
    received_at timestamptz not null default now()
);

create index if not exists paynexa_received_webhooks_received_idx
    on paynexa_received_webhooks (received_at desc);
