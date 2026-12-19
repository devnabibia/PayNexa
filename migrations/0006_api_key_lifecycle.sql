-- API key prefixes support safe identification without storing plaintext credentials.
alter table api_keys
    add column if not exists key_prefix text not null default 'nc_test_legacy';

create index if not exists api_keys_org_active_created_idx
    on api_keys(organization_id, created_at desc)
    where revoked_at is null;
