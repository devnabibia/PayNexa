-- Never automatically reclaim an idempotency reservation after a provider call
-- may have succeeded. A stale in-flight reservation becomes an explicit unknown.
alter table idempotency_keys
    add column if not exists state text not null default 'processing'
    check (state in ('processing', 'completed', 'unknown'));

update idempotency_keys
set state = 'completed'
where response_body is not null and state <> 'completed';

create index if not exists idempotency_keys_state_created_idx
    on idempotency_keys(state, created_at);
