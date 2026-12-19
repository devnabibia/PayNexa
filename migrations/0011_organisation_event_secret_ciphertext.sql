-- Organisation-wide event signing secrets are stored encrypted, not in legacy JSONB.
alter table organizations
    add column if not exists event_secret_ciphertext bytea;

comment on column organizations.event_secret_ciphertext is
    'AES-256-GCM encrypted organisation event signing secret; requires WEBHOOK_ENCRYPTION_KEY';
