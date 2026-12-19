-- Per-key least-privilege permissions. Existing keys keep full access for compatibility.
alter table api_keys
    add column if not exists scopes text[] not null default array['*']::text[];

create index if not exists api_keys_org_scopes_idx
    on api_keys using gin(scopes);
